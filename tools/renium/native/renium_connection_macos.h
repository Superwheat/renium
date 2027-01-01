#pragma once

#include <cerrno>
#include <thread>
#include <unistd.h>

// Runs `then` once whoever asked has closed this connection or ended.
template <class Then>
static void whenClosed(int connection, Then then)
{
    std::thread([connection, then] {
        char none;
        ssize_t got;
        do
            got = read(connection, &none, 1);
        while (got > 0 || (got < 0 && (errno == EAGAIN || errno == EINTR)));
        close(connection);
        then();
    }).detach();
}
