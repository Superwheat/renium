# Refactoring

Good: the game does what it did before. Never stop halfway: Studio's scripts then ask for a module that is not there.

1. Look, in one message.
   - Rename or move: `["sg","-E","[.\"'/](OldA|OldB)\\b"]` finds paths and texts with the old names, `["sg","script.Parent","--in","OldA,OldB"]` what the moved scripts reach from where they are.
   - Split: `["sg","-E","[.:](FnA|FnB)\\b"]` finds who uses the functions that move. The old module goes on offering those that others call; a `pcall` can hide the error.
   - Reuse: search for what the code does, since helpers often have another name.
   - Clean up: `sg --unrequired`, then the first search on those names. A text or a child module may still use them.
2. Change, in one message and in this order, so that nothing asks for what is not there yet: new modules, their callers with `se`, one `ba --batch - --push` with all folders, moves, renames and removals, then `["sg","--requires","NewA"]` and `rbx test --server 'return NewA ~= nil' --client 'return NewView ~= nil'`. `brokenRequires` names users you forgot, not paths you mistyped: compare the paths the search prints.

- Move long blocks by line range with a script that also prints which top-level locals of the old file they use. A syntax check misses those. Then `rbx ps NEW OLD` in one call.
- Many files: `se --all A OLD NEW -f B OLD NEW`. Python and `sed` trip over Windows line ends.
- Files moved in the shell keep their attributes, tags and children too, but only `mv` and `rn` name the `require` lines that break.
- DataStore names stay: a new key resets every player.

Done: no new errors, and after a split or a reuse one action of a player ran the new code. After a reuse search the old form again and name what kept it.
