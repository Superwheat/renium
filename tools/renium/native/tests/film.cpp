// A game that is ready for its next picture after a time that changes, filmed.
#include "../renium_film.h"
#include <cstdio>
#include <vector>

static int failures = 0;

static void check(bool holds, const char* what)
{
    if (!holds)
        std::printf("%s\n", what), ++failures;
}

// How far apart pictures go out that take `draws(n)` of a million ticks a second.
template <typename Draws> static std::vector<std::int64_t> apart(double fps, int count, Draws draws)
{
    FilmPace pace(1e6, fps);
    std::vector<std::int64_t> apart;
    std::int64_t now = pace.Due(5'000'000);
    for (int n = 0; n < count; ++n) {
        const auto due = pace.Due(now + draws(n));
        apart.push_back(due - now);
        now = due;
    }
    return apart;
}

int main()
{
    const auto quick = [](int n) { return std::int64_t{5900 + n * 7919 % 4100}; };
    for (const auto took : apart(60, 600, quick))
        check(took == 16'666, "a quick game does not draw in step with the film");
    for (const auto took : apart(30, 600, quick))
        check(took == 16'666, "a slow film holds the game below 60 pictures a second");
    for (const auto took : apart(24, 600, quick))
        check(took == 13'888, "the pictures of a slow film are not equally far apart");
    const auto busy = apart(30, 600, [](int n) { return std::int64_t{n % 2 ? 11'000 : 21'000}; });
    for (std::size_t n = 30; n < busy.size(); ++n)
        check(busy[n] == 33'333, "a computer that is late for every second picture goes on so");
    for (const auto took : apart(60, 600, [](int) { return std::int64_t{25'000}; }))
        check(took == 25'000, "a slow game waits for the film");

    const auto late = apart(60, 20, [](int n) { return std::int64_t{n == 5 ? 20'000 : 9'000}; });
    check(late[5] == 20'000 && late[6] == 13'332 && late[7] == 16'666, "one late picture moves those after it");
    const auto paused = apart(60, 20, [](int n) { return std::int64_t{n == 5 ? 900'000 : 9'000}; });
    check(paused[5] == 900'000 && paused[6] == 16'666, "the pictures after a pause come too fast");
    return failures;
}
