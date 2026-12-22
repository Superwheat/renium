#pragma once

#include <array>
#include <cstddef>
#include <cstdint>
#include <map>
#include <optional>
#include <string>
#include <string_view>
#include <vector>

namespace renium_layout
{
enum Part
{
    Geometry,
    Toolbars,
    Docks,
};
inline constexpr std::array parts{Geometry, Toolbars, Docks};

inline constexpr std::uint64_t kInputMs = 1000;
inline constexpr std::uint64_t kClickMs = 2000;
inline constexpr std::uint64_t kSwitchBurstMs = 500;
inline constexpr std::uint64_t kOpeningMs = 30000;

inline std::size_t panelCount(std::string_view layout)
{
    std::size_t count = 0;
    for (auto at = layout.find("<Layouts>"); at != layout.npos; at = layout.find("<Layouts>", at + 1))
        ++count;
    return count;
}

class Keeper
{
public:
    std::string ownPanels;
    std::uint64_t pressedAt = 0;

    virtual ~Keeper() = default;
    virtual std::optional<std::string> stored(Part part) = 0;
    virtual std::optional<std::string> current(Part part) = 0;
    virtual void store(Part part, const std::string& value) = 0;

    bool pressed(std::uint64_t now) const { return now - pressedAt <= kClickMs; }

    void attached(Part part, bool newest, std::uint64_t now)
    {
        openedAt = now;
        if (const auto disk = stored(part); newest && disk)
            states[part] = {disk, true, true, true};
        else
            states[part].seen = current(part);
    }

    void restored(std::uint64_t now)
    {
        switchedAt = openedAt = now;
        states[Toolbars] = states[Docks] = {std::nullopt, true};
    }

    void changed(Part part, std::uint64_t now, bool held, bool clicked, bool active)
    {
        State& state = states[part];
        state.dirty = true;
        const bool his = part == Geometry ? clicked || (active && state.seen) : clicked && pressedAt > switchedAt;
        if (!held && !his)
            return;
        if (!state.pending)
            state.since = now;
        state.pending = true;
        state.guessed = false;
    }

    std::uint64_t settle(Part part, std::uint64_t now)
    {
        State& state = states[part];
        const auto value = state.dirty ? current(part) : std::nullopt;
        if (!value)
            return 0;
        const auto disk = stored(part);
        if (part == Docks)
        {
            if (!hasOwnPanels(value) && (hasOwnPanels(state.seen) || hasOwnPanels(disk)))
                return 0;
            if (disk && now < openedAt + kOpeningMs && panelCount(*value) < panelCount(*disk))
                return openedAt + kOpeningMs - now;
        }
        if (state.pending && value != state.seen && value != disk && (!state.guessed || disk == state.seen))
            store(part, *value);
        state = {value};
        return 0;
    }

    void switching(std::uint64_t now)
    {
        for (Part part : parts)
        {
            State& state = states[part];
            if (part != Geometry && state.since >= pressedAt && now - state.since < kSwitchBurstMs)
                state.pending = false;
            else if (state.pending)
                settle(part, now);
        }
        switchedAt = now;
    }

private:
    struct State
    {
        std::optional<std::string> seen;
        bool dirty = false;
        bool pending = false;
        bool guessed = false;
        std::uint64_t since = 0;
    };
    std::array<State, parts.size()> states;
    std::uint64_t switchedAt = 0;
    std::uint64_t openedAt = 0;

    bool hasOwnPanels(const std::optional<std::string>& layout) const
    {
        return layout && layout->find(ownPanels) != layout->npos;
    }
};

struct Setting
{
    std::string_view owner;
    std::string name;
    std::string_view text;
};

inline std::vector<Setting> settingsIn(std::string_view file)
{
    std::vector<Setting> settings;
    std::string_view owner;
    for (auto at = file.find('<'); at != file.npos; at = file.find('<', at + 1))
    {
        const auto close = file.find('>', at);
        if (close == file.npos)
            break;
        const auto tag = file.substr(at + 1, close - at - 1);
        const auto kind = tag.substr(0, tag.find(' '));
        const auto quoted = [&](std::string_view attribute) -> std::string_view {
            const auto start = tag.find(attribute);
            if (start == tag.npos)
                return {};
            const auto value = tag.substr(start + attribute.size());
            return value.substr(0, value.find('"'));
        };
        if (kind == "Item")
            owner = quoted(" class=\"");
        const auto name = quoted(" name=\"");
        if (name.empty())
            continue;
        auto next = close + 1;
        if (!tag.ends_with('/'))
        {
            const auto end = file.find("</" + std::string(kind) + ">", close);
            if (end == file.npos)
                break;
            next = end + kind.size() + 3;
        }
        settings.push_back({owner, std::string(owner) + "." + std::string(name), file.substr(at, next - at)});
        at = next - 1;
    }
    return settings;
}

template<typename His>
std::optional<std::string> mergeSettings(std::string_view before, std::string_view own, std::string_view disk, His his)
{
    std::map<std::string, std::string_view> last, saved;
    for (const auto& setting : settingsIn(before))
        last[setting.name] = setting.text;
    for (const auto& setting : settingsIn(disk))
        saved[setting.name] = setting.text;
    std::string merged;
    const char* copied = own.data();
    bool changed = false;
    for (const auto& setting : settingsIn(own))
    {
        const auto old = last.find(setting.name);
        const auto newer = saved.find(setting.name);
        const bool differs = old == last.end() ? newer == saved.end() : old->second != setting.text;
        if (differs && his(setting.owner))
            changed = true;
        else if (newer != saved.end())
        {
            merged.append(copied, setting.text.data()).append(newer->second);
            copied = setting.text.data() + setting.text.size();
        }
    }
    if (!changed)
        return std::nullopt;
    return merged.append(copied, own.data() + own.size());
}
}
