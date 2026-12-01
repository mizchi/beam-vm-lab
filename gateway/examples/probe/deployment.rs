use super::{AnyError, Server, command, connect, receive, wait_pending};
use futures_util::SinkExt;
use serde_json::{Value, json};
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};
use tokio_tungstenite::tungstenite::Message;

fn ctl(dir: &Path, args: &[&str]) -> Result<Output, AnyError> {
    Ok(Command::new("python3")
        .arg("gateway/deployctl.py")
        .arg("--dir")
        .arg(dir)
        .args(args)
        .output()?)
}

fn change(dir: &Path, args: &[&str]) -> Result<String, AnyError> {
    let out = ctl(dir, args)?;
    if !out.status.success() {
        return Err(String::from_utf8(out.stderr)?.into());
    }
    Ok(String::from_utf8(out.stdout)?)
}

fn observed(dir: &Path, phase: &str) -> Result<Value, AnyError> {
    let out = ctl(dir, &["status", "--wait", "5"])?;
    let status: Value = serde_json::from_slice(&out.stdout)?;
    assert_eq!(status["observedGeneration"], status["desiredGeneration"]);
    assert_eq!(status["phase"], phase, "{status}");
    assert_eq!(out.status.success(), phase != "Failed");
    Ok(status)
}

fn start(path: &Path, dir: &Path) -> Result<(Server, String), AnyError> {
    let mut cmd = Command::new(path);
    cmd.args(["0", "--deployment-dir"]).arg(dir);
    Server::launch(cmd)
}

// Create an external release artifact; the gateway binary never contains these revisions.
fn fixture(
    dir: &Path,
    source: &str,
    tag: u16,
    canary: Option<usize>,
) -> Result<std::path::PathBuf, AnyError> {
    let image = dir.join(format!("guest-{tag}.avm"));
    fs::write(&image, source)?;
    let spec = json!({"apiVersion":"beam-vm-lab/v1alpha1","kind":"Deployment","metadata":{"name":"broker"},
        "spec":{"image":image, "replyTag":tag, "batchSize":1, "canary":canary, "progressDeadlineSeconds":1}});
    let path = dir.join(format!("release-{tag}.json"));
    fs::write(&path, serde_json::to_vec(&spec)?)?;
    Ok(path)
}

pub(super) async fn run(path: &Path) -> Result<(), AnyError> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path();
    let v1 = ["apply", "gateway/deploy/v1.json"];
    let v2 = ["apply", "gateway/deploy/v2.json"];
    let v3 = ["apply", "gateway/deploy/v3.json"];
    let first = change(dir, &v1)?;
    assert_eq!(first, change(dir, &v1)?);
    let (server, url) = start(path, dir)?;
    observed(dir, "Complete")?;
    let mut client = connect(&url).await?; // oldest PID becomes the single canary
    let mut other = connect(&url).await?;
    let mut control = connect(&url).await?;
    let id = command(&mut client, "who").await?;
    let idle = command(&mut other, "who").await?;
    command(&mut control, "hold").await?;
    client.send(Message::text("add 7")).await?;
    wait_pending(&mut control, 1).await?;
    change(dir, &v2)?;
    let canary = observed(dir, "Canary")?;
    assert_eq!(canary["updatedReplicas"], 1);
    assert_eq!(canary["replicas"], 3);
    command(&mut control, "release").await?;
    assert_eq!(receive(&mut client).await?, "ok v2 7");
    assert_eq!(command(&mut other, "add 1").await?, "ok v1 8");
    let mut new = connect(&url).await?;
    assert_eq!(command(&mut new, "add 0").await?, "ok v1 8");

    change(dir, &["pause"])?;
    observed(dir, "Paused")?;
    assert!(!ctl(dir, &["promote"])?.status.success());
    change(dir, &["resume"])?;
    observed(dir, "Canary")?;
    change(dir, &["undo"])?;
    observed(dir, "Complete")?;
    assert_eq!(command(&mut client, "add 1").await?, "ok v1 9");
    assert_eq!(command(&mut client, "who").await?, id);

    change(dir, &v2)?;
    observed(dir, "Canary")?;
    change(dir, &["promote"])?;
    let done = observed(dir, "Complete")?;
    assert_eq!(done["replicas"], done["updatedReplicas"]);
    // Keep other idle across two generations while a second broker awaits a reply.
    command(&mut control, "hold").await?;
    client.send(Message::text("add 5")).await?;
    wait_pending(&mut control, 1).await?;
    change(dir, &v3)?;
    assert_eq!(observed(dir, "Complete")?["updatedReplicas"], 4);
    let old = command(&mut control, "counter").await?;
    command(&mut control, "crash").await?;
    assert_eq!(
        receive(&mut client).await?,
        format!("down v3 {} Killed", old.split_whitespace().nth(1).unwrap())
    );
    assert_eq!(command(&mut other, "who").await?, idle);
    assert_eq!(command(&mut other, "add 1").await?, "ok v3 1");
    assert_eq!(command(&mut client, "who").await?, id);

    // A valid image with the wrong wire reply is rejected before a single real migration.
    let invalid = fixture(
        dir,
        include_str!("../../deploy/broker-v3.avm")
            .replace("reply 3", "reply 55")
            .as_str(),
        99,
        None,
    )?;
    change(dir, &["apply", invalid.to_str().unwrap()])?;
    let rejected = observed(dir, "Failed")?;
    assert_eq!(rejected["updatedReplicas"], 0);
    assert!(rejected["reason"].as_str().unwrap().contains("readiness"));
    assert_eq!(command(&mut client, "add 1").await?, "ok v3 2");
    drop(server);
    let (restarted, url) = start(path, dir)?;
    observed(dir, "Failed")?;
    let mut fresh = connect(&url).await?;
    assert_eq!(command(&mut fresh, "add 1").await?, "ok v3 1");
    change(dir, &["undo"])?; // failed attempt -> stable v3
    observed(dir, "Complete")?;
    change(dir, &["undo"])?; // completed v3 -> previous v2
    observed(dir, "Complete")?;
    assert_eq!(command(&mut fresh, "add 1").await?, "ok v2 2");
    // This canary passes the readiness requests (add 7), but fails on real input 0.
    let mut survivor = connect(&url).await?;
    let survivor_id = command(&mut survivor, "who").await?;
    let broken = fixture(
        dir,
        "module 10 2 0\non_response 3 5\nrecv 1\njz 7\nrequest 1 1\nreply 4\ncurrent\nreply_down 4\ncurrent\nfail",
        4,
        Some(1),
    )?;
    change(dir, &["apply", broken.to_str().unwrap()])?;
    observed(dir, "Canary")?;
    let fault = command(&mut fresh, "add 0").await?;
    assert!(fault.starts_with("down v0 ") && fault.ends_with(" Fail"));
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let latest: Value = serde_json::from_slice(&fs::read(dir.join("status.json"))?)?;
            if latest["phase"] == "Failed" {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        Ok::<_, AnyError>(())
    })
    .await??;
    assert!(
        observed(dir, "Failed")?["reason"]
            .as_str()
            .unwrap()
            .contains("candidate broker")
    );
    assert_eq!(command(&mut survivor, "add 1").await?, "ok v2 3");
    change(dir, &["undo"])?;
    observed(dir, "Complete")?;

    // A busy PID cannot be force-migrated, even when its peers have converged.
    let looping = fixture(
        dir,
        "module 10 2 0\non_response 2 5\nrecv 1\nrequest 1 1\njz 7\nreply 5\ncurrent\nreply_down 5\ncurrent\njump 7",
        5,
        None,
    )?;
    change(dir, &["apply", looping.to_str().unwrap()])?;
    observed(dir, "Complete")?;
    let mut slow = connect(&url).await?;
    command(&mut survivor, "hold").await?;
    slow.send(Message::text("add -3")).await?;
    wait_pending(&mut survivor, 1).await?;
    command(&mut survivor, "release").await?;
    // A zero result enters the looping callback with the original reply address still live.
    wait_pending(&mut survivor, 0).await?;
    let soon = fixture(dir, include_str!("../../deploy/broker-v3.avm"), 3, None)?;
    change(dir, &["apply", soon.to_str().unwrap()])?;
    let deadline = observed(dir, "Failed")?;
    assert_eq!(deadline["reason"], "progress deadline exceeded");
    assert_eq!(deadline["updatedReplicas"], 1);
    assert_eq!(command(&mut survivor, "add 1").await?, "ok v3 1");
    change(dir, &["undo"])?;
    observed(dir, "Complete")?;
    assert_eq!(command(&mut survivor, "add 1").await?, "ok v5 2");
    assert_eq!(command(&mut survivor, "who").await?, survivor_id);
    drop(restarted);
    println!(
        "Deployment: canary 1/3, stable admission, pause/resume, partial undo, v2 -> v3 through idle and pending PIDs, readiness and live canary failures, restart, completed undo and stalled-rollout recovery passed"
    );
    Ok(())
}
