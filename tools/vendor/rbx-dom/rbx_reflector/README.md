# rbx_reflector
Generates the reflection database delivered as part of rbx_dom_lua and rbx_reflection_database.

[`tools/renew-classes.sh`](../../../renew-classes.sh) runs it for a new version of Studio. Its steps:

1. Roblox publishes the API dump of each Studio version, `VERSION-Full-API-Dump.json`.
2. `rbx_reflector defaults-place DUMP OUTPUT.rbxlx` writes a place with one instance of each class.
3. That Studio opens and saves the place, which then holds the default values.
4. `rbx_reflector generate --studio 0.751.0.7511608 --api-dump DUMP --defaults-place PLACE --patches patches OUTPUTS`
   merges the dump, those defaults and the [patches](../patches). An output is the database as MessagePack
   (`.msgpack`) or JSON (`.json`), or the list of methods, events and callbacks (`.txt`).

A saved property that Studio no longer has or no longer saves stays in the database: older places hold it.
