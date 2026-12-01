state = receive(10)
while state:
    reply(20, state)
    state -= 1
