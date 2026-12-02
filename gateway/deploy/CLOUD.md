# WebSocket とアクターを GCP・AWS・Cloudflare に配置する

## 配置先の判断基準

2026-12-02 時点の設計判断。最初の検証先は、状態をどこで分割できるか、ゲストの更新時に何を引き継ぐ必要があるかで選ぶ。

| 要件 | 最初に試す環境 | 判断の根拠 |
| --- | --- | --- |
| ルームごとに状態が閉じ、WebSocket は待機が長い。メッセージの処理が終わるたびに状態を保存できる | Cloudflare Workers + Durable Objects | ルーム名で同じ Object に戻れ、待機中は接続を保って休眠できる。ローカルでは再接続後に同じ要求 ID で加算を再送し、二重適用されないことを確認した。[WebSocket の休眠](https://developers.cloudflare.com/durable-objects/best-practices/websockets/)・[再送の試験](../../experiments/workers/probe.mjs) |
| 常時実行するアクターのスケジューリングを制御したい、または返信待ちの途中で PID・ソケット・返信先を保ってゲストを更新したい | GCP なら GKE、AWS なら EKS に既存の Rust ホストを置く | 単一ホストでは保留要求を新版で完了し、元の接続に返信できた。この保証はホストが稼働し続ける間に限られる。Pod の入れ替えやゾーン喪失では再接続と要求の復元が別途必要になる。[ゲスト更新の試験](README.md)・[ホスト終了時の実測](../EVALUATION.md) |

**判断を見直す条件。** 休眠をまたぐゲスト更新で元の接続に結果を返す条件と、強制終了後に再接続して同じ要求 ID で結果を回収する条件は、ローカルの Workers 試作で満たした。対象は受理済みの入力から処理を再開できる要求。Cloudflare 実環境でも再現できれば、その用途で Workers を候補に加える。要求が失われたり状態が二重に更新されたりした場合は採用を保留する。[ローカル試験の観測](#ローカルで確認できたことと採用を決める試験)

候補が両方残ったら、最も忙しいルームに想定ピークを流し、応答 p99 と再接続から結果を回収するまでの p99 が用途の目標に収まるかを測る。そのうえで同じ接続時間・メッセージ数で費用を比較する。クラウド実環境での性能・復旧時間・費用は未測定。[比較試験の条件](#ローカルで確認できたことと採用を決める試験)

## 接続が切れても意味が変わらないアドレス

現行のホストをローカルで二つ起動した。両方とも最初の接続に `broker 3` と返した。A に `add 7` を送ると 7、B に `add 1` を送ると 1、その後 A に `add 0` を送ると 7 だった。LB の下にこのまま二つ置けば、接続先によって別のカウンタを読む。[ホスト内のカウンタとブローカー](../src/main.rs)

| アプリケーションの識別子 | 所有者と寿命 |
| --- | --- |
| `ActorKey = (tenant, room)` | 同じ順序で処理する必要がある状態の単位。同じ部屋なら別の接続からも同じ値を読む。認証済み tenant と部屋への参加権を入口で検査する |
| ソケット、VM の PID、返信権 | 接続先のプロセスまたは起動中の Object が所有する。ネットワーク越しに呼び出す API には `ActorKey` を渡す |
| `(ActorKey, request_id)` | 再接続後も使う操作の識別子。状態の更新と入力・結果の記録を同一トランザクションに入れる。同じ入力での再送には記録済みの結果を返し、同じ ID の別入力は拒否する |

たとえば `+7` をコミットした直後に接続が切れると、送信側には成否が分からない。再接続時は同じ ID で照会または再送する。重複排除の保存期間はクライアントに約束する再試行期間以上にする。サーバー発の通知も再開する用途では、ルームの連番でイベントを保存し、クライアントの最終受領番号の次から送り直す。外部 API への副作用には別途、送信記録と宛先側の冪等性が要る。

同じ VM 内の送信・監視・一時的なセッション状態はメモリに残し、ホスト喪失後にも保証する操作だけに永続化の往復を払う。Supervisor が子を再起動できる範囲はその VM の内側。ホストをまたぐ専有アクターが必要になった段階で、所有者の世代番号を永続化し、旧所有者からの遅れた書き込みを拒否する仕組みを加える。

## GCP と AWS の配置

両方とも、まず一つのリージョンに、公開 WSS の入口一つと、三つのゾーンに分散した非公開のワーカーノードを置く。TLS を入口で終端し、Pod 当たり一つの単一スレッド VM を動かす。接続受付と状態更新を分け、最初の実装ではルームの値、要求結果を PostgreSQL に置く。どの Pod に再接続しても同じトランザクションを実行できる。加算ならルーム行をロックしてから記録済み ID を確認し、初回だけ加算して結果を保存する。[現行の実行ループ](../src/main.rs)

| | GCP | AWS |
| --- | --- | --- |
| 接続の経路 | Global external Application Load Balancer → GKE Gateway の `HTTPRoute` → Service の Pod バックエンド。GatewayClass は `gke-l7-global-external-managed` | Application Load Balancer → AWS Load Balancer Controller の Ingress → Pod。target type を `ip` にする |
| VM を増やす | GKE Standard の regional cluster。ワーカープールを 3 ゾーンに配置し、Cluster Autoscaler で予約 CPU・メモリを満たすノードを追加 | EKS のワーカーノードを 3 AZ に配置。Karpenter で新しい Pod に合う EC2 容量を確保 |
| 状態と配布物 | Cloud SQL for PostgreSQL の regional HA。ホストイメージは Artifact Registry、ゲストの `.avm` は GCS | RDS for PostgreSQL の Multi-AZ。ホストイメージは ECR、`.avm` は S3 |
| 接続の寿命 | 選んだ LB は通信中の WebSocket を最長 24 時間で閉じる。アイドル時は backend service timeout が効く | ALB の idle timeout は既定 60 秒。アプリの heartbeat 間隔とタイムアウトを合わせる |

接続を受理する前に Origin と認証を検査し、公開ルートを `/ws` に限定する。現行バイナリは loopback 専用で、Origin 付き接続を拒否し、同じソケットで `crash` と `hold` も受け付ける。Pod 向けの listen アドレス、管理操作の分離、readiness、終了処理が公開前の実装項目になる。[GKE Gateway](https://docs.cloud.google.com/kubernetes-engine/docs/how-to/deploying-gateways)・[GCP の WebSocket タイムアウト](https://docs.cloud.google.com/load-balancing/docs/https/request-distribution)・[EKS の ALB と Pod ターゲット](https://docs.aws.amazon.com/eks/latest/userguide/alb-ingress.html)・[ALB の idle timeout](https://docs.aws.amazon.com/elasticloadbalancing/latest/application/edit-load-balancer-attributes.html)

DB の HA が復旧するのは永続化済みの状態まで。ゾーン障害の際、失われた Pod のソケットは張り直し、未応答の要求は同じ ID で再開する。リージョン全体の停止への対応はこの構成の範囲外。DB の一行に直列化する方式では人気ルームの上限がある。実測で上限に達したら、順序が必要な操作だけを一つの所有者に残し、読み出し・通知配信を分割する。[GKE regional cluster](https://docs.cloud.google.com/kubernetes-engine/docs/concepts/regional-clusters)・[GKE Cluster Autoscaler](https://docs.cloud.google.com/kubernetes-engine/docs/concepts/cluster-autoscaler)・[EKS と Karpenter](https://docs.aws.amazon.com/eks/latest/best-practices/karpenter.html)・[Cloud SQL HA](https://docs.cloud.google.com/sql/docs/postgres/high-availability)・[RDS Multi-AZ](https://docs.aws.amazon.com/AmazonRDS/latest/UserGuide/Concepts.MultiAZSingleStandby.html)

クラスタ管理を避けたい場合、GCP は Cloud Run、AWS は ALB + ECS on Fargate にも同じコンテナを置ける。Cloud Run の WebSocket はリクエスト期限が最長 60 分で、再接続先の affinity は best effort。Fargate では ALB の IP ターゲットをタスクに向け、ECS Service Auto Scaling でタスク数を変える。どちらも上の論理アドレスと再送規約を使える。[Cloud Run の WebSocket](https://docs.cloud.google.com/run/docs/triggering/websockets)・[ECS と ALB](https://docs.aws.amazon.com/AmazonECS/latest/developerguide/alb.html)・[ECS Service Auto Scaling](https://docs.aws.amazon.com/AmazonECS/latest/developerguide/service-auto-scaling.html)

### Pod 数の決め方

既存の WebSocket はハンドシェイクで選ばれた Pod に残る。増設で受けられるのは、それ以降の新規接続と再接続。接続数だけで判断すると一つの活発なルームを見落とし、CPU だけだとアイドル接続でファイル記述子やメモリを使い切る。

1. 実際のペイロード、TLS 経路、DB 書き込みを含めて、接続数と毎秒のメッセージ到着数を独立に増やす。p99 の目標を満たす一台当たりの運用値を `C` 接続、`Q` 件/秒とし、同時にその負荷を受けられるか確かめる。RSS に加えて cgroup のメモリ、ソケット、保留要求、イベントループの遅れを測る。
2. 通常時の必要台数を `R = max(ceil(総接続数 / C), ceil(総到着率 / Q))` と置く。3 ゾーン均等配置なら、最大の 1 ゾーンを失っても `N - ceil(N / 3) >= R` となる台数を用意する。**計算例**として、3 万接続、一台 5,000 接続、到着率が制約にならなければ R は 6、各ゾーン 3 台の計 9 台となる。5,000 は仮定値。障害直後の再接続と TLS ハンドシェイクの集中にも別に余力を取る。
3. HPA に Pod ごとの接続数・到着率を custom metrics として渡す。3 ゾーンに均等なら各目標を概ね `2C/3`、`2Q/3` として余力を取り、端数や予想ピークも含めて上の式を満たす台数を下限にする。ゾーン分散には topology spread を使う。Pod ごとのキュー滞留時間と最大値も監視する。特定 Pod が満杯なら新しい接続を制限し、クライアントにジッター付きバックオフをさせる。平均値を下げても、すでにつながっている忙しい接続は移動しない。[Kubernetes HPA](https://kubernetes.io/docs/tasks/run-application/horizontal-pod-autoscale/)
4. 縮退は安定化時間を設け、一回一台に制限する。削除対象のどの Pod でも、新規 upgrade の受付停止 → LB への反映待ち → 保留要求の完了待ち → 残った接続に再接続を促す、の順で終了できるようにする。LB の drain 期限と Pod の termination grace period にこの時間を織り込む。プロセス強制終了時は通常の再送経路を使う。[GKE の connection draining](https://docs.cloud.google.com/kubernetes-engine/docs/how-to/configure-gateway-resources#configure_connection_draining_timeout)・[ALB の deregistration delay](https://docs.aws.amazon.com/elasticloadbalancing/latest/application/edit-target-group-attributes.html)・[Pod の終了手順](https://kubernetes.io/docs/concepts/workloads/pods/pod-lifecycle/#pod-termination)

### ホストとゲストのリリース

ホストのコンテナは digest で固定し、Deployment の `maxSurge: 1`、`maxUnavailable: 0` で順番に入れ替える。新 Pod は安定版のゲストを読み、受付可能になってから ready にする。旧 Pod のソケットは縮退と同じ手順で閉じる。[Kubernetes Deployment](https://kubernetes.io/docs/concepts/workloads/controllers/deployment/)

ゲスト更新ではホストを生かす。クラスタ単位で `generation / stable digest / target digest / 対象 Pod` を記録し、コントローラが Pod ごとの結果を集計する。各 Pod のエージェントが GCS または S3 からイメージを取り、SHA-256 を照合してから、専用のローカルディレクトリに既存形式で適用する。現行の `canary: 1` を 10 Pod に一斉適用すると最大 10 接続が候補版になる。クラスタで一接続を試すには、まず一つの稼働 Pod だけに一枠を割り当てる。消失した Pod の枠は停止を確認してから再配分する。昇格済みの安定版はクラスタに記録し、新 Pod もそこから開始する。制御停止時は既存 Pod が最後に受理した版で処理を続ける。[現在の一台用コントローラと切り戻しの条件](README.md)

## Cloudflare Workers と Durable Objects の配置

`クライアント → 入口 Worker → env.ROOMS.getByName(ActorKey) → Room Durable Object`。入口は認証とルーティングを担い、Room が WebSocket を受理し、同じ部屋の変更を一か所で処理する。部屋が増えれば独立した Object が増える。部屋一つにすべての接続を集めた場合、その部屋の書き込み能力は横に増えない。公式の一つの Object 当たり 1,000 req/s はソフトリミットで、この VM の達成値ではない。離れた利用者同士が同じ部屋に入ると、入口から Object の所在までの通信も p99 に入る。[配置と分割の指針](https://developers.cloudflare.com/durable-objects/best-practices/architecture-guidance/)・[DO の制限](https://developers.cloudflare.com/durable-objects/platform/limits/)・[データの配置](https://developers.cloudflare.com/durable-objects/reference/data-location/)

- **実行**　VM コアを `wasm32-unknown-unknown` にビルドして Worker に同梱する。Tokio の listener は DO のイベントハンドラに置き換える。受信のたびに命令予算の範囲で VM を進める。無限に runnable なゲストや短い周期でポーリングする制御ループは休眠の利点を失う。設計上はゲストをメッセージ境界で止め、必要な仕事があれば次のイベントや永続的な alarm で再開する。[Workers の Wasm モジュール](https://developers.cloudflare.com/workers/runtime-apis/webassembly/)・[DO の休眠条件](https://developers.cloudflare.com/durable-objects/concepts/durable-object-lifecycle/)
- **休眠と障害**　Hibernation API はアイドル時の WebSocket を維持できるが、Rust ヒープは破棄される。接続に付随する小さな情報は attachment、ルーム状態・要求結果・ゲストの版は SQLite-backed DO Storage に置く。返信待ちを休眠越しに保証するには、処理段階、相手、要求 ID を保存して復元する必要がある。Object の強制リセットや回線切断では、クライアントも同じ部屋へ再接続する。[WebSocket の休眠と attachment](https://developers.cloudflare.com/durable-objects/best-practices/websockets/)・[DO Storage](https://developers.cloudflare.com/durable-objects/api/sqlite-storage-api/)
- **配布**　Worker 本体の更新と AVM ゲストの更新を独立させる。Worker の現行既定は更新を最大 300 秒遅延する。期限前に休眠できれば Hibernation API の接続を保って新版へ移れる。処理が続いて期限に達した場合や強制リセットでは再接続が要る。ゲストだけを替える案では、R2 に digest をキーに `.avm` を置き、対象ルームを選んでイベント境界で検証・移行し、版と状態を一緒に保存する。ロールバックには逆方向の状態互換性が要る。この形式なら Workers 上で任意の Wasm バイト列を動的コンパイルする必要もない。[DO のコード更新](https://developers.cloudflare.com/durable-objects/deployments/durable-objects-code-updates/)・[休眠後にコードを更新するときの接続](https://developers.cloudflare.com/changelog/post/2026-10-30-durable-objects-deferred-code-updates/)

## ローカルで確認できたことと、採用を決める試験

`just workers-test` は Rust の VM コアと二世代のカウンタゲストを Core Wasm にし、ローカルの `workerd` で実際の WebSocket を開く。Node.js 24、Rust の `wasm32-unknown-unknown` ターゲット、`workerd` が必要。PATH 外のバイナリは `just workers-test /path/to/workerd` で指定できる。[Wasm の入口](../../experiments/workers/counter.rs)・[Durable Object](../../experiments/workers/room.mjs)・[試験コード](../../experiments/workers/probe.mjs)

```text
hibernation: new instance, same socket, deferred y replied by v2 with total 9
restart: deferred z completed to 12 on disk, replay returned 12, next total 13
```

workerd 2026-11-03 で確認した。部屋 A の v1 に `+2` を保留させ、12 秒待つ。試験用の更新イベントで起きた Object のインスタンス ID が変わったことを照合し、完了イベントを送ると元の WebSocket に v2 の結果 9 が届く。次の `+3` は受理直後に workerd を SIGKILL し、同じ SQLite ディレクトリを読んで完了させる。再送は保存済みの 12 を返し、次の別要求は 13 を返す。完了イベントの重複と同じ ID での別入力も検査する。[ローカル構成](../../experiments/workers/test.capnp)

SQLite に持つのはルームの値とゲスト版、要求の入力・処理段階・接続識別子または完了結果。更新と結果の保存を同時にコミットする。VM は完了イベントごとに保存値から作り直すため、VM の PID、メールボックス、実行スタックの保存は今後の課題。ゲストは同梱した v1 と v2 を切り替え、下流の完了と版の切り替えはループバック専用の試験イベントで起こす。Cloudflare 本番の Worker 更新や公衆回線での性能は未検証。[1 万待機接続のネイティブ実測](../EVALUATION.md)

| 次の試験 | 採用判断に使う観測 |
| --- | --- |
| 1 万のアイドル接続と同じ受信レートを、少数の活発な部屋と多数の静かな部屋に偏らせる | 同じクライアント地域・ペイロードで p99、過負荷拒否、再接続時間を比較。GKE/EKS は必要 Pod・ノード数、Workers は Object ごとの CPU・請求対象の稼働時間・ストレージ書き込みを取り、接続時間当たりの費用を比べる。[DO の課金単位](https://developers.cloudflare.com/durable-objects/platform/pricing/) |
| GKE/EKS で台数を倍増後、一台を縮退し、さらに一ゾーンを失う | 増設前の接続が残る場所、新規接続の分布、受付回復までの時間、コミット直後に返信を失った要求の二重更新件数を測る |
| Workers での休眠・強制リセット、各環境のホスト更新、保留中のゲスト更新を別々に起こす | 生き残ったソケット、同じ要求 ID の最終結果、保持したゲスト版、復旧 p99 を記録。保留要求の消失・二重適用があれば、その用途には採用しない |
