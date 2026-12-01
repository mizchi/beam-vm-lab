-module(lab_broker).
-behaviour(gen_statem).
-export([init/1, callback_mode/0, handle_event/4, code_change/4]).

-ifdef(V2).
-vsn(v2).
-define(VERSION, v2).
waiting(Observer, From, Request) ->
    #{observer => Observer, from => From, request => Request}.
unpack(#{observer := Observer, from := From, request := Request}) ->
    {Observer, From, Request}.
code_change(v1, waiting, {Observer, From, Request}, []) ->
    {ok, waiting, waiting(Observer, From, Request)};
code_change(v1, idle, Observer, []) ->
    {ok, idle, Observer}.
-else.
-vsn(v1).
-define(VERSION, v1).
waiting(Observer, From, Request) -> {Observer, From, Request}.
unpack(Data) -> Data.
code_change(v1, State, Data, []) -> {ok, State, Data}.
-endif.

callback_mode() -> handle_event_function.
init(Observer) -> {ok, idle, Observer}.

handle_event({call, From}, {add, Delta}, idle, Observer) ->
    case whereis(lab_protocol_counter) of
        undefined ->
            {keep_state_and_data, [{reply, From, {error, unavailable}}]};
        Child ->
            Request = gen_server:send_request(Child, {add, Delta}),
            Observer ! {forwarded, self(), Child},
            {next_state, waiting, waiting(Observer, From, Request)}
    end;
handle_event({call, From}, {add, _}, waiting, _) ->
    {keep_state_and_data, [{reply, From, busy}]};
handle_event(info, Message, waiting, Data) ->
    {Observer, From, Request} = unpack(Data),
    case gen_server:check_response(Message, Request) of
        {reply, {v1, Count}} ->
            {next_state, idle, Observer, [{reply, From, {ok, ?VERSION, Count}}]};
        {error, {Reason, Child}} ->
            {next_state, idle, Observer, [{reply, From, {error, ?VERSION, Child, Reason}}]};
        no_reply -> keep_state_and_data
    end;
handle_event(_Type, _Event, _State, _Data) -> keep_state_and_data.
