# Refactoring

Good: the game does what it did before. Never stop halfway: Studio's scripts then ask for a module that is not there.

1. Look, in one message.
   - Split: `["sr","Big","--outline"]`.
   - Rename or move: `["sg","-w","-e","OldA","-e","OldB"]` finds the texts that name them. The requires follow by themselves.
   - Reuse: search for what the code does, since helpers often have another name.
   - Clean up: `sg --unrequired`, then the same search on those names. A text may still use them.
   - Old API and types: `ck src --types` lists type errors as Studio does and the old names of Roblox's API.
2. Change and test, in one message. The answers list the requires they rewrote (`rewrittenRequires`) and what is left to you: `brokenRequires`, `undefinedNames`.
   - Split: `["se","Big:FnA,FnB,120-310","--to","NewModule"]` takes along what only they use, and Big goes on offering what others call. A refusal gives the call that works.
   - Move, rename: `["mv","OldA","OldB","-I","ReplicatedStorage.Shop"]` makes the folder too, `["rn","OldA","NewA"]`. Many of them, all or nothing: `ba --batch - --push`.
   - The same text in many scripts: `["se","src/ServerScriptService","OLD","NEW","--all"]`.
   - Old API: `["se","src","--modernize"]` writes the new names that do the same for certain and lists the others for you. `["se","src","--strict"]` begins every script without a type error under it with `--!strict`.
   - At the end `rbx test --server 'return NewA ~= nil' --client 'return NewView ~= nil'`. It also names scripts that have waited 5 s in a `WaitForChild` nothing can end.

- Files moved in the shell keep their attributes, tags and children too, but only `mv`, `rn` and the batch rewrite the requires.
- DataStore names stay: a new key resets every player.

Done: no new errors, and after a split or a reuse one action of a player ran the new code. After a reuse search the old form again and name what kept it.
