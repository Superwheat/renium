#pragma once

#include <atomic>
#include <utility>

// A game that turns its view with the mouse takes that of whoever is at the
// computer together with the focus. Studio gives the focus to the view of a
// game when a test starts, and each time somebody comes to the window. In a
// test that Renium started it goes back at once, until they click into the
// game. Who comes to a game that leaves the mouse alone is in it at once.
namespace renium_game_mouse
{
// Whether such a test runs here and nobody has clicked into its game yet.
static bool isWithheld();
static void give();
// What has the focus while Studio is in front, and what the mouse is over.
static void* focused();
static void* under();
static void focus(void* widget);
static bool isGame(const void* widget);
static bool isShown(const void* widget);
// Where somebody goes on beside `game`: in what had the focus, or its window.
static void* instead(const void* game, void* before);
static double seconds();
// Whether what somebody presses goes to the game.
static void tell(bool plays);

// Until the test runs, its view still shows the place.
static bool starts = false;
static double cameAt = 0;
// The game of this test has asked for the mouse.
static bool takes = false;
// Somebody comes with a click into the game, or from the view it began in.
static bool enters = false;
// Somebody was in the view when a test took its place, and has clicked nowhere
// else since.
static bool waits = false;
static void* view = nullptr;
// The focus was put where no key goes to, as a game was not to have it.
static bool isAside = false;
// Tests were started here, and somebody clicked into the game of the last one.
static bool knows = false;
static std::atomic<bool> clicked{false};

static void keepFrom(void* game, void* before)
{
    view = game;
    void* const other = instead(game, before);
    isAside = isAside || other != before;
    focus(other);
}

static void onFocus(void* before, void* now)
{
    const bool comes = !before && now;
    if (comes)
        cameAt = seconds();
    if (!now)
        enters = false;
    if (!now || !isWithheld())
        return;
    if (isGame(now))
    {
        view = now;
        const bool isLet = (comes || enters) && !starts && !takes;
        if (!isLet)
            keepFrom(now, waits ? nullptr : before);
    }
    // While Studio builds a test it hands the focus on from panel to panel.
    else if (void* const window = instead(now, nullptr); waits && now != window)
        starts ? focus(window) : void(waits = false);
}

static void onAsk()
{
    void* const game = focused();
    if (!isWithheld() || !isGame(game))
        return;
    takes = waits = true;
    keepFrom(game, nullptr);
}

static void onKey()
{
    void* const now = focused();
    // Who looked on until the test was over goes on in the view.
    if (isAside && now && !isWithheld() && now == instead(now, nullptr) && isShown(view))
    {
        isAside = false;
        focus(view);
    }
    tell(isGame(focused()));
}

static void onPress(double at)
{
    const bool inGame = isGame(under());
    tell(inGame);
    enters = false;
    if (!inGame)
        waits = isAside = false;
    if (!inGame || starts || !isWithheld())
        return;
    // The click that brings Studio to the front gives a game no mouse.
    if (at > cameAt && focused())
    {
        clicked = true;
        give();
    }
    else
        enters = true;
}

static void onStart()
{
    starts = knows = true;
    takes = enters = clicked = false;
    tell(false);
    void* const now = focused();
    if (!now)
        return;
    void* const window = instead(now, nullptr);
    waits = isGame(now) || (waits && now == window);
    if (isGame(now))
        keepFrom(now, nullptr);
}

static void onJoin()
{
    if (!std::exchange(starts, false))
    {
        // Somebody can be in the game already: in a window that the test
        // opened, or after a restart of Renium.
        if ((clicked || !knows) && isGame(focused()))
            give();
    }
    else if (waits && view && isShown(view))
    {
        enters = true;
        focus(view);
        enters = false;
    }
}
}
