#!/usr/bin/env escript
-mode(compile).
-export([init/1]).

main([Mode]) when Mode =:= "reply"; Mode =:= "crash" ->
    ok = logger:set_module_level(supervisor, critical),
    Dir = filename:dirname(escript:script_name()),
    Counter = filename:join([Dir, "..", "lifecycle", "lab_counter.erl"]),
    BrokerSource = filename:join(Dir, "lab_broker.erl"),
    load(lab_counter, Counter, []),
    load(lab_broker, BrokerSource, []),
    {ok, Sup} = supervisor:start_link(?MODULE, self()),
    Original = started(),
    Broker = whereis(lab_protocol_broker),

    %% Hold the worker so the in-flight request survives the broker upgrade.
    ok = sys:suspend(Original),
    Pending = gen_statem:send_request(Broker, {add, 7}),
    forwarded(Broker, Original),
    timeout = gen_statem:wait_response(Pending, 0),
    busy = gen_statem:call(Broker, {add, 100}, 5000),
    ok = sys:suspend(Broker),
    {waiting, {Observer, From, Request}} = sys:get_state(Broker),
    load(lab_broker, BrokerSource, [{d, 'V2'}]),
    {error, _} = sys:change_code(Broker, lab_broker, unsupported, []),
    {waiting, {Observer, From, Request}} = sys:get_state(Broker),
    ok = sys:change_code(Broker, lab_broker, v1, []),
    {waiting, #{observer := Observer, from := From, request := Request}} = sys:get_state(Broker),

    {Active, Result, NextCount} = case Mode of
        "reply" ->
            ok = sys:resume(Original),
            {Original, {ok, v2, 7}, 8};
        "crash" ->
            exit(Original, kill),
            Replacement = started(),
            true = Original =/= Replacement,
            {Replacement, {error, v2, Original, killed}, 1}
    end,
    ok = sys:resume(Broker),
    {reply, Result} = gen_statem:wait_response(Pending, 5000),
    Broker = whereis(lab_protocol_broker),
    {counter, Active, worker, [lab_counter]} = lists:keyfind(counter, 1, supervisor:which_children(Sup)),
    {ok, v2, NextCount} = gen_statem:call(Broker, {add, 1}, 5000),
    forwarded(Broker, Active),
    BrokerRef = monitor(process, Broker),
    CounterRef = monitor(process, Active),
    unlink(Sup),
    ok = gen_server:stop(Sup, shutdown, 5000),
    shutdown(BrokerRef, Broker),
    shutdown(CounterRef, Active),
    io:format("~s: broker=~p stayed alive, pending=~p, next counter=~p count=~p, tree stopped~n",
              [Mode, Broker, Result, Active, NextCount]).

init(Observer) ->
    Counter = #{id => counter, restart => permanent, modules => [lab_counter],
                start => {gen_server, start_link, [{local, lab_protocol_counter}, lab_counter, Observer, []]}},
    Broker = #{id => broker, restart => permanent, modules => [lab_broker],
               start => {gen_statem, start_link, [{local, lab_protocol_broker}, lab_broker, Observer, []]}},
    {ok, {#{strategy => one_for_one, intensity => 1, period => 60}, [Counter, Broker]}}.

load(Module, Source, Options) ->
    {ok, Module, Beam} = compile:file(Source, [binary, report, warnings_as_errors | Options]),
    {module, Module} = code:load_binary(Module, Source, Beam).

started() ->
    receive {started, Pid} -> Pid after 5000 -> error(counter_did_not_start) end.

forwarded(Broker, Pid) ->
    receive {forwarded, Broker, Pid} -> ok after 5000 -> error(request_not_forwarded) end.

shutdown(Ref, Pid) ->
    receive
        {'DOWN', Ref, process, Pid, shutdown} -> ok
    after 5000 -> error({missing_shutdown, Pid})
    end.
