// A game with a limit of its own, as Studio has one, filmed.
#include "../renium_film.h"
#include "../renium_fps_policy.h"
#include <algorithm>
#include <cstdio>
#include <vector>

static int failures = 0;

static void check(bool holds, const char* what)
{
    if (!holds)
        std::printf("%s\n", what), ++failures;
}

struct Game {
    // What it keeps to where the limit says nothing.
    int own = 60;
    std::int32_t limit = 0;
    // Its seconds beside those of the film, in thousandths.
    std::int64_t slower = 1'000;
    // Microseconds a picture waited for the film, and how long after the one before.
    std::vector<std::int64_t> waits{}, apart{}, film{};

    template <typename Takes> void play(FilmPace& pace, int count, Takes takes, bool someone = false)
    {
        for (int n = 0; n < count; ++n) {
            begins = std::max(begins + slower * 1'000 / (limit ? limit : own), out);
            const auto ready = begins + takes(n);
            const auto due = pace.Due(ready, someone);
            waits.push_back(due - ready);
            apart.push_back(due - out);
            out = due;
            if (!pace.Early(out)) pace.Taken(out), film.push_back(out);
        }
    }
    void goes(std::size_t from, std::int64_t step, std::int64_t waits_most, const char* what) const
    {
        for (auto n = from; n < apart.size(); ++n)
            check(std::abs(apart[n] - step) <= step / 16 && waits[n] <= waits_most, what);
    }

    std::int64_t begins = 5'000'000, out = 0;
};

static std::int64_t quick(int n) { return 1'000 + n * 7919 % 1'000; }

// A game that `rbx fps` holds, and its frames a second in the last second.
struct Held {
    int own = 60;
    bool keeps = true;
    std::int32_t limit = 0;
    renium_fps::Pace pace{};
    std::chrono::steady_clock::time_point now{std::chrono::hours(1)};
    std::int64_t waited = 0;

    double goes(double seconds)
    {
        const std::chrono::duration<double> one{1};
        const auto end = now + std::chrono::round<std::chrono::nanoseconds>(seconds * one);
        int frames = 0;
        for (waited = 0; now < end; ++frames) {
            const auto waits = pace.Waits(this, now);
            waited += waits.count();
            now += waits + std::chrono::round<std::chrono::nanoseconds>(one / (keeps && limit ? limit : own));
        }
        return frames / seconds;
    }
};

static void held()
{
    for (const int most : {5, 30, 60, 144, 500}) {
        Held game{1'000};
        game.pace.Hold(most, &game.limit);
        game.goes(1);
        check(std::abs(game.goes(10) - most) <= 0.02 * most + 1 && game.limit == most && game.waited == 0, "a held game waits for more than Studio's limit");
        game.pace.Hold(most, &game.limit);
        check(game.goes(1) <= most + 1, "asking again lets the game go");
        game.pace.Hold(0, nullptr);
        check(game.limit == 0 && game.goes(1) > 999, "the limit stays after the hold");
    }
    Held slow{60};
    slow.pace.Hold(240, &slow.limit);
    check(slow.goes(5) < 61 && slow.limit == 0, "a hold above its frame rate makes a game faster");
    for (const bool known : {true, false}) {
        Held deaf{240, false};
        deaf.pace.Hold(30, known ? &deaf.limit : nullptr);
        deaf.goes(3);
        check(std::abs(deaf.goes(10) - 30) < 1 && deaf.limit == 0, "a game that does not keep to Studio's limit is not held");
    }
    Held game;
    game.pace.Hold(30, &game.limit);
    game.goes(1);
    game.pace.Hold(20, &game.limit);
    check(game.goes(5) < 21 && game.limit == 20, "another number does not hold");
    for (const bool film_first : {true, false}) {
        Held both;
        Game filmed;
        const auto hold = [&] { both.pace.Hold(20, &both.limit), both.goes(1); };
        if (!film_first) hold();
        FilmPace pace(1e6, 60, &both.limit);
        filmed.play(pace, 30, quick);
        if (film_first) {
            check(both.limit == 60, "a film does not set the limit");
            hold();
        }
        check(both.limit == 20, "a film makes a held game faster");
        if (film_first) {
            pace.End();
            check(both.limit == 20, "the end of a film lets a held game go");
            both.pace.Hold(0, nullptr);
        } else {
            both.pace.Hold(0, nullptr);
            check(both.limit == 60, "the end of a hold takes the film its pace");
            pace.End();
        }
        check(both.limit == 0, "a film and a hold together leave their limit behind");
    }
}

int main()
{
    held();
    struct { int own; double fps; int rate; } const rates[]{
        {60, 60, 60}, {60, 30, 60}, {60, 24, 72}, {60, 7, 63}, {240, 60, 240}, {240, 24, 240}, {100, 60, 120}, {1000, 60, 240}, {30, 30, 60}};
    for (const auto& [own, fps, rate] : rates) {
        Game game{own};
        {
            FilmPace pace(1e6, fps, &game.limit);
            game.play(pace, 400, [](int n) { return 1'000 + n * 7919 % 200; });
            check(game.limit == rate, "the game does not draw a multiple of the film's pictures, as many as before");
            game.goes(40, 1'000'000 / rate, 1'000'000 / rate / 4, "a game that keeps to the limit waits for the film");
        }
        check(game.limit == 0, "the limit stays after the film");
    }

    for (const auto fps : {60.0, 30.0})
        for (const int late : {12'000, 30'000, 900'000}) {
            Game game;
            FilmPace pace(1e6, fps, &game.limit);
            game.play(pace, 300, [&](int n) { return n ? quick(n) : late; });
            game.goes(40, 16'667, 3'000, "every picture waits since the first one was late");
            game.play(pace, 300, [&](int n) { return n ? quick(n) : late; });
            check(game.limit == 60, "one late picture slows the game");
            game.apart.erase(game.apart.begin(), game.apart.begin() + 300);
            game.waits.erase(game.waits.begin(), game.waits.begin() + 300);
            game.goes(20, 16'667, 3'000, "every picture waits since one was late");
        }

    for (const auto fps : {60.0, 30.0, 24.0})
        for (const int slower : {997, 1'000, 1'003}) {
            Game game;
            game.slower = slower;
            FilmPace pace(1e6, fps, &game.limit);
            game.play(pace, 3'000, [](int n) { return 1'000 + n * 7919 % 6'000; });
            check(game.limit == (fps == 24 ? 72 : 60), "a game with uneven pictures is made slower or faster");
            for (std::size_t n = 20; n < game.film.size(); ++n)
                check(std::abs(game.film[n] - game.film[n - 1] - 1e6 / fps) < 6'500, "the film takes a picture beside the right one");
        }

    // The first ones of a film come a little faster.
    Game eager{70};
    FilmPace calmed(1e6, 60, &eager.limit);
    eager.play(calmed, 30, quick);
    check(eager.limit == 60, "the game draws twice as many pictures as before");

    Game busy;
    FilmPace slowed(1e6, 30, &busy.limit);
    busy.play(slowed, 600, [](int n) { return n % 2 ? 11'000 : 21'000; });
    check(busy.limit == 30, "a computer that is late for every second picture goes on so");
    Game slow;
    FilmPace followed(1e6, 60, &slow.limit);
    slow.play(followed, 600, [](int) { return 25'000; });
    for (const auto wait : slow.waits)
        check(wait <= 16'667 / 4, "a slow game waits for the film");

    Game unknown{240};
    FilmPace without(1e6, 60, nullptr);
    unknown.play(without, 600, quick);
    check(unknown.limit == 0 && *std::ranges::max_element(unknown.waits) <= 2'000, "a game without a known limit is held back");

    Game played{144};
    {
        FilmPace pace(1e6, 60, &played.limit);
        played.play(pace, 60, quick);
        check(played.limit == 120, "a film does not set the limit");
        const auto before = played.waits.size();
        played.play(pace, 200, quick, true);
        check(played.limit == 0 && *std::max_element(played.waits.begin() + before, played.waits.end()) == 0, "a film holds the game of someone who plays");
        played.play(pace, 60, quick);
        check(played.limit == 120, "a film does not go on in step once nobody plays");
    }

    std::int32_t other = 75;
    {
        FilmPace pace(1e6, 30, &other);
        Game game;
        game.play(pace, 30, quick);
        check(other == 60, "a limit that was there is not replaced");
        pace.End();
        check(other == 75, "the limit that was there does not come back");
        other = 90;
    }
    check(other == 90, "a film that has ended changes the limit");
    {
        FilmPace pace(1e6, 30, &other);
        Game game;
        game.play(pace, 30, quick);
        other = 120;
    }
    check(other == 120, "a limit that somebody else set in the film is lost");
    std::int32_t stray = 123'456'789;
    {
        FilmPace pace(1e6, 30, &stray);
        Game game;
        game.play(pace, 30, quick);
    }
    check(stray == 123'456'789, "a number that is no limit is written over");
    return failures != 0;
}
