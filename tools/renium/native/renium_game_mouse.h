#pragma once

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
// Somebody came with a click into the game.
static bool enters = false;

static void onFocus(void* before, void* now)
{
    const bool comes = !before && now;
    if (comes)
        cameAt = seconds();
    if (!now)
        enters = false;
    const bool isLet = (comes || enters) && !starts && !takes;
    if (now && !isLet && isWithheld() && isGame(now))
        focus(instead(now, before));
}

static void onAsk()
{
    void* const game = focused();
    if (!isWithheld() || !isGame(game))
        return;
    takes = true;
    focus(instead(game, nullptr));
}

static void onKey() { tell(isGame(focused())); }

static void onPress(double at)
{
    const bool inGame = isGame(under());
    tell(inGame);
    enters = false;
    if (!inGame || starts || !isWithheld())
        return;
    // The click that brings Studio to the front gives a game no mouse.
    if (at > cameAt && focused())
        give();
    else
        enters = true;
}

static void onStart()
{
    starts = true;
    takes = enters = false;
    tell(false);
    if (void* game = focused(); isGame(game))
        focus(instead(game, nullptr));
}

// Somebody can be in the game already: in a window that the test opened, or
// after a restart of Renium.
static void onJoin()
{
    if (!std::exchange(starts, false) && isGame(focused()))
        give();
}
}
