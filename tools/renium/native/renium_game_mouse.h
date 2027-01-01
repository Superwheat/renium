#pragma once

#include <utility>

// The engine takes the mouse of whoever is at the computer together with the
// focus. Studio gives that to the view of a game when a test starts, and each
// time somebody comes to the window. In a test that Renium started it goes back
// at once, until they click into the game.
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

// Until the test runs, its view still shows the place.
static bool starts = false;
static double cameAt = 0;

static void onFocus(void* before, void* now)
{
    if (!before && now)
        cameAt = seconds();
    if (now && isWithheld() && isGame(now))
        focus(instead(now, before));
}

static void onPress(double at)
{
    // The click that brings Studio to the front is not one into its game.
    if (isWithheld() && !starts && at > cameAt && focused() && isGame(under()))
        give();
}

static void onStart()
{
    starts = true;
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
