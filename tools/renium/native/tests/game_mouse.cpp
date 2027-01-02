// Plays a person at a computer where tests and games of their own run in Studio,
// in every order, and asks after each step who has their mouse.
#include "../renium_game_mouse.h"

#include <cstdio>
#include <string>

namespace
{
enum Widget { None, Window, Panel, View };
const char* kNames[] = {"nothing", "the window", "a panel", "the view"};

// Studio as Qt and its engine make it, with or without Renium.
struct Studio
{
    const bool renium;
    Widget front = None, last = View, mouse = None;
    bool test = false, clicked = false, plays = false;
    double time = 1, came = 0;
    bool starts = false;
    static inline Studio* now = nullptr;

    void set(Widget widget)
    {
        last = widget;
        if (front != None && widget != front)
            tell(std::exchange(front, widget), widget);
    }

    void tell(Widget before, Widget after)
    {
        if (renium)
            renium_game_mouse::onFocus(at(before), at(after));
    }

    static void* at(Widget widget) { return widget == None ? nullptr : &kNames[widget]; }
    static Widget of(const void* widget) { return widget ? static_cast<Widget>(static_cast<const char* const*>(widget) - kNames) : None; }

    void come()
    {
        if (front == None)
            tell(None, front = last);
    }

    void leave()
    {
        if (front != None)
            tell(std::exchange(front, None), None);
    }

    // Windows brings the press before Qt hears that Studio came to the front, a Mac after.
    void click(Widget widget, bool windows)
    {
        mouse = widget;
        const double pressed = time;
        time += 0.01;
        if (!windows)
            come();
        if (renium)
            renium_game_mouse::onPress(pressed);
        come();
        set(widget);
    }

    bool holds() const { return plays && front == View; }
};
}

namespace renium_game_mouse
{
static bool isWithheld() { return Studio::now->test && !Studio::now->clicked; }
static void give() { Studio::now->clicked = true; }
static void* focused() { return Studio::at(Studio::now->front); }
static void* under() { return Studio::at(Studio::now->mouse); }
static void focus(void* widget) { Studio::now->set(Studio::of(widget)); }
static bool isGame(const void* widget) { return Studio::of(widget) == View; }
static void* instead(const void*, void* before) { return Studio::at(before && !isGame(before) ? Studio::of(before) : Window); }
static double seconds() { return Studio::now->time; }
}

int main()
{
    // Somebody comes as by the taskbar, clicks on the view or a panel, and
    // leaves; Renium starts a test, which runs, and ends; they start a Play, or
    // Renium itself starts anew.
    constexpr char kSteps[] = {'c', 'v', 'p', 'l', 'T', 'R', 'E', 'P', 'D'};
    constexpr int kChoices = sizeof(kSteps), kLength = 7;
    int orders = 1;
    for (int at = 0; at < kLength; ++at)
        orders *= kChoices;
    for (int order = 0; order < orders * 2; ++order)
    {
        const bool windows = order % 2;
        Studio with{true}, without{false};
        renium_game_mouse::starts = false;
        renium_game_mouse::cameAt = 0;
        std::string taken;
        bool started = false, runs = false, own = false, theirs = false;
        for (int at = 0, rest = order / 2; at < kLength; ++at, rest /= kChoices)
        {
            const char step = kSteps[rest % kChoices];
            const Widget had = with.front;
            taken += step;
            for (Studio* studio : {&with, &without})
            {
                Studio::now = studio;
                studio->time += 1;
                switch (step)
                {
                case 'c': studio->come(); break;
                case 'v': studio->click(View, windows); break;
                case 'p': studio->click(Panel, windows); break;
                case 'l': studio->leave(); break;
                case 'T':
                    studio->test = true;
                    studio->clicked = studio->plays = false;
                    if (studio->renium)
                        renium_game_mouse::onStart();
                    break;
                case 'R':
                    if (!started)
                        break;
                    studio->plays = true;
                    studio->set(View);
                    if (studio->renium)
                        renium_game_mouse::onJoin();
                    break;
                case 'E': studio->test = studio->plays = false; break;
                case 'P':
                    studio->test = false;
                    studio->plays = true;
                    studio->set(View);
                    break;
                case 'D':
                    if (!studio->test || !studio->plays)
                        break;
                    studio->clicked = false;
                    if (studio->renium)
                        renium_game_mouse::onJoin();
                    break;
                }
            }
            switch (step)
            {
            case 'T': started = true, runs = own = theirs = false; break;
            case 'R': runs = runs || started; break;
            case 'E': started = runs = own = false; break;
            case 'P': own = true, started = runs = false; break;
            case 'v': theirs = theirs || (runs && had != None); break;
            case 'D': theirs = theirs && with.front == View; break;
            }
            const bool may = own || (runs && theirs);
            const char* wrong = with.holds() && !may ? "a test has the mouse"
                : runs && theirs && step == 'v' && !with.holds() ? "a click into the game does not give it the mouse"
                : own && step == 'P' && with.holds() != (with.front != None) ? "a Play of theirs does not get the mouse"
                : own && (step == 'c' || step == 'v' || step == 'p') && with.holds() != without.holds() && with.last == without.last ? "a Play of theirs differs"
                : (step == 'T' || step == 'R') && had == Panel && !(runs && theirs) && with.front != Panel ? "a test takes the focus from a panel"
                : nullptr;
            if (!wrong)
                continue;
            std::fprintf(stderr, "FAILED: %s after %s on %s, the focus is in %s\n", wrong, taken.c_str(), windows ? "Windows" : "a Mac", kNames[with.front]);
            return 1;
        }
    }
    std::puts("PASS: a test has the mouse only of somebody who clicked into it");
    return 0;
}
