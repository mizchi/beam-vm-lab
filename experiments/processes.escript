#!/usr/bin/env escript
%%! +S 1:1
-mode(compile).

main([]) ->
    io:put_chars(erlang:system_info(system_version)),
    echo_benchmark(),
    idle_benchmark(10000).

echo_benchmark() ->
    Echo = spawn_link(fun echo/0),
    Payloads = [{atom, ping},
                {binary256, binary:copy(<<1>>, 256)},
                {list256, lists:duplicate(256, 1)}],
    lists:foreach(fun({Label, Payload}) ->
        roundtrips(Echo, Payload, 2000),
        Count = 20000,
        Samples = [begin
            Start = erlang:monotonic_time(nanosecond),
            roundtrips(Echo, Payload, Count),
            (erlang:monotonic_time(nanosecond) - Start) / Count
        end || _ <- lists:seq(1, 5)],
        Median = lists:nth(3, lists:sort(Samples)),
        io:format("~p ns/roundtrip median=~.1f batch_means=~w~n",
                  [Label, Median, [round(S) || S <- Samples]])
    end, Payloads),
    Echo ! stop.

echo() ->
    receive
        {From, _Payload} -> From ! ack, echo();
        stop -> ok
    end.

roundtrips(_Echo, _Payload, 0) -> ok;
roundtrips(Echo, Payload, N) ->
    Echo ! {self(), Payload},
    receive ack -> roundtrips(Echo, Payload, N - 1)
    after 5000 -> error(echo_timeout)
    end.

idle_benchmark(Count) ->
    erlang:garbage_collect(),
    Before = rss_kib(),
    Pids = [spawn(fun idle/0) || _ <- lists:seq(1, Count)],
    wait_until_idle(Pids, 100),
    erlang:garbage_collect(),
    After = rss_kib(),
    Sizes = lists:foldl(fun(Pid, Counts) ->
        [{memory, Bytes}, {message_queue_len, 0}] =
            process_info(Pid, [memory, message_queue_len]),
        maps:update_with(Bytes, fun(N) -> N + 1 end, 1, Counts)
    end, #{}, Pids),
    io:format("idle=~p process_info_bytes_to_count=~w~n", [Count, Sizes]),
    io:format("vm_rss_kib before=~p after=~p~n", [Before, After]),
    lists:foreach(fun(Pid) -> Pid ! stop end, Pids).

idle() ->
    receive stop -> ok end.

wait_until_idle([], _) -> ok;
wait_until_idle(_, 0) -> error(idle_timeout);
wait_until_idle(Pids, Tries) ->
    Pending = [Pid || Pid <- Pids, process_info(Pid, status) =/= {status, waiting}],
    case Pending of
        [] -> ok;
        _  -> timer:sleep(2), wait_until_idle(Pending, Tries - 1)
    end.

rss_kib() ->
    case os:type() of
        {unix, _} ->
            Output = os:cmd("ps -o rss= -p " ++ os:getpid()),
            case string:to_integer(string:trim(Output)) of
                {KiB, []} when is_integer(KiB) -> KiB;
                _ -> unavailable
            end;
        _ -> unavailable
    end.
