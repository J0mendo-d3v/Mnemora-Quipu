# Mnemora-Quipu — project-level pi configuration

This file is **intentionally project-scoped**: it makes the Mnemora-Quipu extension load
only while you work inside this repository, never globally. Other projects are unaffected.

Pi reads project declarations only after project trust is granted for this directory
(pi asks once; it is your own code — review `tools/typescript/src/` if you want to be sure).

The package is referenced by absolute path from this repo, so `pi install --local` was
NOT used to keep this file portable between machines; adjust the path below if you move
the clone. `pi list` shows what actually loaded; `/reload` re-reads it.
