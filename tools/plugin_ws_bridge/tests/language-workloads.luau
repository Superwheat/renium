-- A copy of a screen in another language takes its texts from the entries
-- AutoLocalize would take them from, and gets its own back.
local fs = require("@lune/fs")
local luau = require("@lune/luau")

local KINDS = { ScreenGui = "GuiBase2d", TextLabel = "GuiBase2d", TextBox = "GuiBase2d" }
local function item(class, name, props, children)
	local made = { ClassName = class, Name = name, AutoLocalize = true, TextBounds = { X = 1, Y = 1 } }
	for key, value in props or {} do
		made[key] = value
	end
	function made:IsA(kind)
		return class == kind or KINDS[class] == kind
	end
	function made:GetChildren()
		return children or {}
	end
	return made
end

local entries = {
	{ Source = "Shop", Values = { de = "Laden", ["pt-br"] = "Loja" } },
	{ Source = "Screen", Values = { de = "Bildschirm" } },
	{ Source = "Screen", Context = "Main.Window.Screen", Values = { de = "Fliegengitter" } },
	{ Source = "{Player} bought {item}", Values = { de = "{Player} hat {item}" } },
	{ Source = "{Player} bought {item:translate} for {price}", Values = { de = "{Player} kaufte {item:translate} ({price})" } },
	{ Source = "Sword", Values = { de = "Schwert" } },
}
local tables = { item("LocalizationTable", "Texts", { GetEntries = function() return entries end }) }
local environment = {
	game = {
		GetService = function(_, name)
			return if name == "RunService"
				then { Heartbeat = { Wait = function() end } }
				else { GetDescendants = function() return tables end }
		end,
	},
}
local Languages = luau.load(fs.readFile("tools/plugin_ws_bridge/BridgeLanguages.module.luau"), { environment = environment })()

local title = item("TextLabel", "Title", { Text = "Shop" })
local net = item("TextLabel", "Screen", { Text = "Screen" })
local other = item("TextLabel", "Kind", { Text = "Screen" })
local news = item("TextLabel", "News", { Text = "Ann bought Sword for 1,500 (sale)" })
local player = item("TextLabel", "Player", { Text = "Shop", AutoLocalize = false })
local field = item("TextBox", "Search", { Text = "", PlaceholderText = "Find an item" })
local count = item("TextLabel", "Count", { Text = "12" })
local window = item("Frame", "Window", {}, { title, net, other, news, player, field, count })
local screen = item("ScreenGui", "Main", {}, { window })

local shown = Languages.show(screen, "de")
assert(title.Text == "Laden" and other.Text == "Bildschirm" and net.Text == "Fliegengitter", "the entry with the nearest Context wins")
assert(news.Text == "Ann kaufte Schwert (1,500 (sale))", news.Text)
assert(player.Text == "Shop" and count.Text == "12", "AutoLocalize off and numbers stay")
assert(shown.texts == 5 and shown.untranslated == 1 and shown.named[1] == "Find an item")

shown = Languages.show(screen, "pt")
assert(title.Text == "Loja" and other.Text == "Screen" and shown.untranslated == 3, "what a language lacks shows the source again")

Languages.show(screen, "long")
assert(#title.Text == 8 and #field.PlaceholderText == 18 and field.Text == "", field.PlaceholderText)
assert(string.find(news.Text, "%(sale%) mmmmmm mmmmmm mm$"), "what is added breaks over lines as words do")
