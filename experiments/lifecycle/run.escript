#!/usr/bin/env escript
-mode(compile).
-export([init/1]).

main([]) ->
    ok = logger:set_module_level(supervisor, critical),
    Source = filename:join(filename:dirname(escript:script_name()), "lab_counter.erl"),
    V1 = compile_counter(Source, []),
    V2 = compile_counter(Source, [{d, 'V2'}]),
    {ok, {lab_counter, [OldVsn]}} = beam_lib:version(V1),
    {module, lab_counter} = code:load_binary(lab_counter, Source, V1),
    {ok, Sup} = supervisor:start_link(?MODULE, self()),
    Original = started(),
    {v1, 41} = gen_server:call(Original, {add, 41}),
    Down = monitor(process, Original),
    exit(Original, kill),
    receive {'DOWN', Down, process, Original, killed} -> ok
    after 5000 -> error(missing_down)
    end,
    Restarted = started(),
    true = Original =/= Restarted,
    [{counter, Restarted, worker, [lab_counter]}] = supervisor:which_children(Sup),
    0 = sys:get_state(Restarted),
    io:format("restart: ~p -> ~p, DOWN=killed, state 41 -> 0~n", [Original, Restarted]),

    {v1, 7} = gen_server:call(Restarted, {add, 7}),
    Probe = spawn(lab_counter, probe, []),
    v1 = probe_version(Probe),
    ok = sys:suspend(Restarted),
    Pending = gen_server:send_request(Restarted, {add, 2}),
    {module, lab_counter} = code:load_binary(lab_counter, Source, V2),
    v1 = probe_version(Probe),
    false = code:soft_purge(lab_counter),
    {error, _} = sys:change_code(Restarted, lab_counter, unsupported_version, []),
    7 = sys:get_state(Restarted),
    ok = sys:change_code(Restarted, lab_counter, OldVsn, []),
    #{count := 7} = sys:get_state(Restarted),
    ok = sys:resume(Restarted),
    {reply, {v2, 9}} = gen_server:wait_response(Pending, 5000),
    #{count := 9} = sys:get_state(Restarted),
    [{counter, Restarted, worker, [lab_counter]}] = supervisor:which_children(Sup),
    io:format("upgrade: same pid ~p, rejected migration kept 7, v1 migration -> #{count => 7}, queued +2 -> {v2,9}~n", [Restarted]),

    Probe ! switch,
    v2 = probe_version(Probe),
    true = code:soft_purge(lab_counter),
    io:format("old-code probe: v1 -> v2 after qualified tail call; soft_purge false -> true~n"),
    Probe ! stop,

    %% Leave the driver outside the failing tree to observe escalation.
    SupDown = monitor(process, Sup),
    unlink(Sup),
    exit(Restarted, kill),
    receive {'DOWN', SupDown, process, Sup, shutdown} -> ok
    after 5000 -> error(missing_supervisor_shutdown)
    end,
    io:format("restart limit: second crash exceeded intensity=1, supervisor DOWN=shutdown~n").

%% Supervisor callback. Each worker notifies the driver from init/1.
init(Observer) ->
    Child = #{id => counter, start => {gen_server, start_link, [lab_counter, Observer, []]},
              restart => permanent, modules => [lab_counter]},
    {ok, {#{strategy => one_for_one, intensity => 1, period => 3600}, [Child]}}.

compile_counter(Source, Defines) ->
    {ok, lab_counter, Binary} = compile:file(Source, [binary, report, warnings_as_errors | Defines]),
    Binary.

started() ->
    receive {started, Pid} -> Pid after 5000 -> error(missing_child) end.

probe_version(Probe) ->
    Probe ! {version, self()},
    receive {Probe, Version} -> Version after 5000 -> error(missing_version) end.
