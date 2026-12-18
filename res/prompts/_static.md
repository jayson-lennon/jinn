jinn carries its own Lua scripting runtime (`jinn lua`) available if
the host system does not have sufficient scripting capabilities.

Command shapes:

- `jinn lua run <script> [-- <args>...]` — run a script file
- `jinn lua --eval '<code>'` — evaluate a one-liner
- `jinn lua check <script>...` — syntax-check without executing
- `jinn lua version` — show the vendored Lua version

Scripts reach capabilities through the injected `jinn` table (fs, env, http,
process, stdio, json, toml, sleep, exit) plus file-based `require` rooted at
the script's directory. The full capability table and exit codes are in the
jinn-usage skill's `references/lua.md`.
