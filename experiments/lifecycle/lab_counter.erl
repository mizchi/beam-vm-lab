-module(lab_counter).
-behaviour(gen_server).
-export([init/1, handle_call/3, handle_cast/2, code_change/3, probe/0]).

-ifdef(V2).
-define(VERSION, v2).
-vsn(v2).
init(Observer) ->
    Observer ! {started, self()},
    {ok, #{count => 0}}.
handle_call({add, Delta}, _From, State = #{count := Count}) ->
    NewCount = Count + Delta,
    {reply, {v2, NewCount}, State#{count := NewCount}}.
code_change(v1, Count, []) when is_integer(Count) ->
    {ok, #{count => Count}}.
-else.
-define(VERSION, v1).
-vsn(v1).
init(Observer) ->
    Observer ! {started, self()},
    {ok, 0}.
handle_call({add, Delta}, _From, Count) ->
    NewCount = Count + Delta,
    {reply, {v1, NewCount}, NewCount}.
code_change(_FromVersion, State, _Extra) ->
    {ok, State}.
-endif.

handle_cast(_Message, State) ->
    {noreply, State}.

%% Local recursion stays in the same code generation until we explicitly switch.
probe() ->
    receive
        {version, Caller} ->
            Caller ! {self(), ?VERSION},
            probe();
        switch -> ?MODULE:probe();
        stop -> ok
    end.
