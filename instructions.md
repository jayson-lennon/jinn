# Testing Sign in with ChatGPT (`openai-sub`)

Branch `openai-oauth`, commit `8b4a107c7`. Build with `just build`. Binary: `target\debug\jinn.exe` (Windows) or `target/debug/jinn` (Linux/macOS).

**Windows, once, before the first build:** this branch adds a `.gitattributes` that stops git rewriting line endings in files the build hashes. It does not fix a working tree that was already checked out with the rewrite applied. After pulling, run:

- PowerShell: `git rm --cached -r . | Out-Null; git reset --hard`
- bash: `git rm --cached -r . >/dev/null && git reset --hard`

(Or clone fresh.) Without this the first build fails in `jinn-canvas` with a sha256 mismatch on a `LICENSE` file.

Every step has a **PowerShell** and a **bash** version. Use yours.

## Do these two things first

**1. Back up `providers.toml`.** This branch retires the `openai-responses` backend; a block naming it will be skipped.

- PowerShell: `Copy-Item "$env:APPDATA\jinn\providers.toml" "$env:APPDATA\jinn\providers.toml.bak"`
- bash: `cp ~/.config/jinn/providers.toml ~/.config/jinn/providers.toml.bak`

**2. Set up an isolated jinn.** Copy the block for your shell **once per terminal window**. After that, type `jinn <anything>` as normal. Nothing touches your real jinn files.

`JINN_PATHS_ROOT` is what isolates the run: without it jinn falls back to your real config and data directories, and a `jinn auth login` would land in your real `auth.json`. Set it in every terminal before the first `jinn` command, and run `§4` with **no** `api_key_env` variable exported (see §4).

**PowerShell:**
```powershell
$R = "C:\jinn-test"
New-Item -ItemType Directory -Force "$R\root" | Out-Null
$env:JINN_PATHS_ROOT = "$R\root"
function jinn { & .\target\debug\jinn.exe --db-path "$R\sessions.db" --config "$R\root\config\jinn\jinn.toml" --log-file "$R\jinn.log" @args }
jinn install
```

**bash:**
```bash
R=/tmp/jinn-test
mkdir -p "$R/root"
export JINN_PATHS_ROOT="$R/root"
jinn() { ./target/debug/jinn --db-path "$R/sessions.db" --config "$R/root/config/jinn/jinn.toml" --log-file "$R/jinn.log" "$@"; }
jinn install
```

Where things live after that:

| what | PowerShell | bash |
|---|---|---|
| `providers.toml` — **edit this** | `$R\root\config\jinn\providers.toml` | `$R/root/config/jinn/providers.toml` |
| `auth.json` — the saved sign-in | `$R\root\data\jinn\auth.json` | `$R/root/data/jinn/auth.json` |
| log — **send this** | `$R\jinn.log` | `$R/jinn.log` |

`JINN_PATHS_ROOT` must be an absolute path (jinn panics on a relative one). Your real files — `%APPDATA%\jinn` / `%LOCALAPPDATA%\jinn` on Windows, `~/.config/jinn` / `~/.local/share/jinn` on Linux — are never touched.

---

## 1. Sign in

```
jinn auth login openai
```

Browser opens to `auth.openai.com`. Log in, click Allow. Terminal prints:

```
Signed in to openai as you@example.com.
Name it in providers.toml: account = "you@example.com"
```

Check:
- `jinn auth list` → one line: `openai  <label>  <email>  <scope>`.
- `auth.json` has `client_id` starting `oaiapp_`, plus `access_token` and `refresh_token`.
- bash only: `ls -l "$R/root/data/jinn/auth.json"` shows `-rw-------`. (No Windows equivalent.)

Log (needs `jinn -v …`; see **Logs** below): one `INFO` line `sign-in exchanged: access token received` with `issued_client_id=true rotated=true expires_in_s=3600`.

Variants: `--no-browser` prints the URL instead of opening it. `--label work` saves under a name (used in §5). Closing the tab without Allow → after 10 min: "The browser did not come back in time."

## 2. Add the block

Append to `providers.toml`:

```toml
[providers.chatgpt]
backend = "openai-sub"
account = "you@example.com"    # exactly what `jinn auth list` showed
```

No `models`, `api_key_env`, or `base_url`.

Config errors you should see at launch, each naming the field:

| you wrote | jinn says |
|---|---|
| no `account` | `uses backend 'openai-sub' and needs account = "<label>" naming a signed-in account` |
| `api_key_env` as well | `which signs in rather than reads an API key: remove api_key_env` |
| `extra_body` with `temperature` | `whose route rejects \`temperature\`: remove it from extra_body` |

## 3. First send

Launch `jinn`, pick a model under `chatgpt`, send a message. Expect a normal reply. Then send something that runs a tool ("run `pwd`"). If the second request 400s, rerun with `--dump-requests "$R\dumps"` (bash: `"$R/dumps"`) and include those files.

If you get `… is not signed in to OpenAI`, the `account` value doesn't match `auth list` exactly. Fix and resend; no restart.

## 4. No sign-in yet

Run this with **no** `api_key_env` variable exported (`unset OPENAI_API_KEY` / `Remove-Item Env:OPENAI_API_KEY`). The "no API keys" notice is keyed on resolved API keys, so any exported one suppresses it.

Fresh scratch root, block present, no sign-in: launch `jinn -v`. A notice names `jinn auth login openai`, and `chatgpt` models are marked `✗` in the picker — **those rows cannot be selected** (Enter on one does nothing), which is the picker's half of the contract. To see the send-time half, put the model in the session by hand: in `$R\root\state\jinn\state.toml` (bash: `$R/root/state/jinn/state.toml`) write `last_model = {single = "chatgpt/gpt-5"}`, relaunch, and send. You get an `Error` entry naming the command, and the log carries `INFO dispatch refused: not signed in`. Then run `jinn auth login openai` in another terminal and resend — works without restart.

## 5. Refresh

**5a.** In `auth.json`, under `accounts.<label>`, set `expires_at` to ~3 min from now:
- PowerShell: `[DateTimeOffset]::UtcNow.AddMinutes(3).ToUnixTimeSeconds()`
- bash: `date -d '+3 min' +%s` (macOS: `date -v+3M +%s`)

Send a message. Launch with `-vv` for this step. Log shows `DEBUG access token near expiry: refreshing` then `INFO access token refreshed rotated=true expires_in_s=3600`. `auth.json` now has a new `expires_at` ~60 min out and a different `refresh_token`.

**5b. Two jinn windows.** The web UI binds a fixed port (`8388` by default), so a second instance on the same config fails at launch. Give the second its own: copy `$R\root` to `$R\root2` (bash: `$R/root` → `$R/root2`), and in `$R\root2\config\jinn\jinn.toml` set `[webui] bind = "127.0.0.1:8389"`. Point a second terminal's `JINN_PATHS_ROOT` at `$R\root2` (and its own `--db-path`). Do 5a, then send from both within a minute. Both succeed. Log shows one `access token refreshed` and one `refresh skipped: another jinn refreshed this account while we waited`.

**5c. Dead credential.** In `auth.json` set `refresh_token` to `"garbage"`. Send. Expect an `Error` entry naming `jinn auth login openai`, and in the log:
```
WARN token endpoint refused the refresh   status=400 code=invalid_grant terminal=true
WARN sign-in cleared: the refresh token is dead, the user must sign in again
```
The account is gone from `auth.json`; `jinn auth list` is empty.

The refresh only runs when the **access** token is near expiry. A garbage `refresh_token` with a fresh `expires_at` is not detected: do 5a first so the next send refreshes.

**5d. Stale lock.** No jinn running. Create `$R\root\data\jinn\auth.json.lock` (bash: `$R/root/data/jinn/auth.json.lock`) and set its mtime 3 min back:
- PowerShell: `(Get-Item "$R\root\data\jinn\auth.json.lock").LastWriteTime = (Get-Date).AddMinutes(-3)`
- bash: `touch -d '-3 min' "$R/root/data/jinn/auth.json.lock"`

Do 5a and send. Log shows `WARN clearing a credential lock left by a jinn that died holding it lock_age_s=180`, then a normal refresh (launch with `-vv` for the refresh line).

## 6. Two accounts

```
jinn auth login openai --label personal
jinn auth login openai --label work
```

```toml
[providers.chatgpt]
backend = "openai-sub"
account = "personal"

[providers.chatgpt-work]
backend = "openai-sub"
account = "work"
```

Two providers in the picker. Signing in as account B under label `personal` is refused: "A different ChatGPT account signed in than the one this label is saved as."

## 7. Logout, API key, retired backend

- `jinn auth logout openai` (add `--label work` with two accounts) has three outcomes, all removing the account from `auth.json`:
  ```
  Signed out of openai account `<label>`.                                            ← revoke accepted
  Removed openai account `<label>` (OpenAI refused to revoke it: <code>, HTTP <status>). The token may still be valid at OpenAI.   ← OpenAI refused
  Removed openai account `<label>` (the provider could not be reached to revoke it). ← no answer (pull the network, then run it)
  ```
- API key still works: `[providers.openai]` / `backend = "openai-api"` / `api_key_env = "OPENAI_API_KEY"`.
- `backend = "openai-responses"` → "Some providers were not loaded" notice.
- Freehand template + any OpenAI Responses model → `Error` entry refusing it.

---

## Logs

Every "log shows X" above needs a verbosity flag; the default writes only `WARN` and above.

- `-v` — `INFO` lines (`access token refreshed`, `dispatch refused: not signed in`, `sign-in exchanged`).
- `-vv` — `DEBUG` lines (`access token near expiry: refreshing`).

`RUST_LOG` is honoured but, in TUI mode, goes to the log **file** only — jinn prints a notice saying so. You do not need it: `-v`/`-vv` control the file too.

---

## If something fails

**Send:** the terminal's one-line error, `$R\jinn.log` / `$R/jinn.log` in full, and any `--dump-requests` files. Never send `auth.json`.
