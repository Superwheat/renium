#include "../renium_opened_windows.h"

#include <cstdio>

using namespace renium_plugins::quiet;

int main()
{
    const auto at = [](double seconds) {
        return Clock::time_point{} + std::chrono::milliseconds(static_cast<int>(1000 * (100 + seconds)));
    };
    int failed = 0;
    // When an agent and a person pressed something, when the person typed, and
    // when the window opens.
    const struct { double ours, theirs, typed, opens; bool isAgents; } opened[] = {
        {0, -60, -60, 0.3, true},
        {0, -60, -60, 9, true},
        {0, -60, -60, 11, false},
        {0, 0.1, -60, 0.3, false},
        {0, -1, -60, 0.3, true},
        // The dialog of the person took three seconds, in which an agent pressed something.
        {0, -1, -60, 2.5, false},
        {0, -60, 0.1, 1, true},
        {0, -60, 0.1, 2.5, false},
    };
    for (const auto& one : opened)
        if (Inputs{at(one.ours), at(one.theirs), at(one.typed)}.isAgents(at(one.opens)) != one.isAgents)
            std::printf("opened at %g after %g, %g and %g\n", one.opens, one.ours, one.theirs, one.typed), ++failed;
    // When an agent pressed something last and when it last used the window
    // that the person's press at 0 may show.
    const struct { double ours, used; bool shows; } pressed[] = {
        {-1, -1, false},
        {-1, -11, true},
        {-11, -11, true},
        {-11, -3, true},
        {-5, -9, false},
    };
    for (const auto& one : pressed)
        if (Inputs{at(one.ours), {}, {}}.shows(at(one.used), at(0)) != one.shows)
            std::printf("a press %g after an agent's and %g after its use\n", -one.ours, -one.used), ++failed;
    return failed;
}
