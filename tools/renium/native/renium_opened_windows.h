// Whose a window is that opens in Studio while an agent and a person work there.
#pragma once

#include <chrono>

namespace renium_plugins::quiet {
using Clock = std::chrono::steady_clock;

constexpr std::chrono::seconds kOpensWithin{10};
// A menu comes a quarter of a second after the click on it, or later where
// Studio is busy.
constexpr std::chrono::seconds kMenuOpensWithin{2};

// When an agent did something last, and a person: what can open a window, or a letter.
struct Inputs {
    Clock::time_point ours, theirs, typed;

    // Beside somebody who works there only what comes at once is an agent's.
    bool isAgents(Clock::time_point now) const {
        const bool alone = ours > typed && now - theirs >= kOpensWithin;
        return ours > theirs && now - ours < (alone ? kOpensWithin : kMenuOpensWithin);
    }

    // Whether the input of a person shows a window out of sight that an agent
    // `used` last then: it may be one they wait for.
    bool shows(Clock::time_point used, Clock::time_point now) const {
        return now - ours > kOpensWithin || now - used > kOpensWithin;
    }
};
}
