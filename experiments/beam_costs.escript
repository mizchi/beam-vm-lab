#!/usr/bin/env escript
%%! +S 1:1
-mode(compile).

main([]) ->
    io:put_chars(erlang:system_info(system_version)),
    Iterations = 3000000,
    samples("xorshift32 ns/iteration", Iterations, fun() ->
        3066713987 = xorshift32(Iterations, 1)
    end),
    lists:foreach(fun({Label, Seed}) ->
        samples(Label, Iterations, fun() -> Seed = flip(Iterations, Seed) end)
    end, [{"xor small ns/iteration", 7}, {"xor big ns/iteration", (1 bsl 80) bor 7}]),
    lists:foreach(fun scan_benchmark/1, [0, 1024, 8192]).

xorshift32(0, X) -> X;
xorshift32(N, X) ->
    A = (X bxor (X bsl 13)) band 16#ffffffff,
    B = A bxor (A bsr 17),
    C = (B bxor (B bsl 5)) band 16#ffffffff,
    xorshift32(N - 1, C).

flip(0, X) -> X;
flip(N, X) -> flip(N - 1, X bxor 1).

scan_benchmark(Backlog) ->
    {message_queue_len, 0} = process_info(self(), message_queue_len),
    lists:foreach(fun(_) -> self() ! noise end, lists:seq(1, Backlog)),
    Count = 1000,
    Label = io_lib:format("receive backlog=~p ns/match", [Backlog]),
    samples(Label, Count, fun() -> matches(Count) end),
    {reductions, Before} = process_info(self(), reductions),
    matches(Count),
    {reductions, After} = process_info(self(), reductions),
    io:format("receive backlog=~p reductions/match=~.2f~n", [Backlog, (After - Before) / Count]),
    {message_queue_len, Backlog} = process_info(self(), message_queue_len),
    lists:foreach(fun(_) -> receive noise -> ok end end, lists:seq(1, Backlog)).

matches(0) -> ok;
matches(N) ->
    self() ! wanted,
    receive wanted -> matches(N - 1) end.

samples(Label, Count, Work) ->
    Work(),
    Times = [begin
        Start = erlang:monotonic_time(nanosecond),
        Work(),
        (erlang:monotonic_time(nanosecond) - Start) / Count
    end || _ <- lists:seq(1, 7)],
    io:format("~s median=~.2f samples=~w~n",
              [Label, lists:nth(4, lists:sort(Times)), [round(T * 100) / 100 || T <- Times]]).
