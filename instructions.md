# Testing Sign in with ChatGPT (`openai-sub`)

Branch `openai-oauth`, commit `dc45a7ebd`. Build with `just build`. Binary: `target\debug\jinn.exe` (Windows) or `target/debug/jinn` (Linux/macOS).

Every step has a **PowerShell** and a **bash** version. Use yours.

## Do these two things first

**1. Back up `providers.toml`.** This branch retires the `openai-responses` backend; a block naming it will be skipped.

- PowerShell: `Copy-Item "$env:APPDATA\jinn\providers.toml" "$env:APPDATA\jinn\providers.toml.bak"`
- bash: `cp ~/.config/jinn/providers.toml ~/.config/jinn/providers.toml.bak`

**2. Set up an isolated jinn.** Copy the block for your shell **once per terminal window**. After that, type `jinn <anything>` as normal. Nothing touches your real jinn files.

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

Log: one `INFO` line `sign-in exchanged: access token received` with `issued_client_id=true rotated=true expires_in_s=3600`.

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

Fresh scratch root, block present, no sign-in: launch `jinn`. A notice names `jinn auth login openai`; `chatgpt` models are greyed out. Pick one and send → an `Error` entry naming the command. Then run `jinn auth login openai` in another terminal and resend — works without restart.

## 5. Refresh

**5a.** In `auth.json`, under `accounts.<label>`, set `expires_at` to ~3 min from now:
- PowerShell: `[DateTimeOffset]::UtcNow.AddMinutes(3).ToUnixTimeSeconds()`
- bash: `date -d '+3 min' +%s` (macOS: `date -v+3M +%s`)

Send a message. Log shows `DEBUG access token near expiry: refreshing` then `INFO access token refreshed rotated=true expires_in_s=3600`. `auth.json` now has a new `expires_at` ~60 min out and a different `refresh_token`.

**5b. Two jinn windows.** Do 5a, then send from both within a minute. Both succeed. Log shows one `access token refreshed` and one `refresh skipped: another jinn refreshed this account while we waited`.

**5c. Dead credential.** In `auth.json` set `refresh_token` to `"garbage"`. Send. Expect an `Error` entry naming `jinn auth login openai`, and in the log:
```
WARN token endpoint refused the refresh   status=400 code=refresh_token_invalidated terminal=true
WARN sign-in cleared: the refresh token is dead, the user must sign in again
```
The account is gone from `auth.json`; `jinn auth list` is empty.

**5d. Stale lock.** No jinn running. Create `$R\root\data\jinn\auth.json.lock` (bash: `$R/root/data/jinn/auth.json.lock`) and set its mtime 3 min back:
- PowerShell: `(Get-Item "$R\root\data\jinn\auth.json.lock").LastWriteTime = (Get-Date).AddMinutes(-3)`
- bash: `touch -d '-3 min' "$R/root/data/jinn/auth.json.lock"`

Do 5a and send. Log shows `WARN clearing a credential lock left by a jinn that died holding it lock_age_s=180`, then a normal refresh.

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

- `jinn auth logout openai` (add `--label work` with two accounts) → `Signed out of openai account …`. Offline: "Removed openai account … (the provider could not be reached to revoke it)."
- API key still works: `[providers.openai]` / `backend = "openai-api"` / `api_key_env = "OPENAI_API_KEY"`.
- `backend = "openai-responses"` → "Some providers were not loaded" notice.
- Freehand template + any OpenAI Responses model → `Error` entry refusing it.

---

## Before you send the log

Make sure no token is in it.

**PowerShell:**
```powershell
$auth = Get-Content "$R\root\data\jinn\auth.json" -Raw | ConvertFrom-Json
$tokens = foreach ($a in $auth.accounts.PSObject.Properties.Value) { $a.access_token; $a.refresh_token; $a.id_token }
$tokens.Count    # must be 3 x accounts, NOT 0
$tokens | ForEach-Object { @(Select-String -Path "$R\jinn.log" -SimpleMatch $_.Substring(0,16)).Count }    # every line must be 0
```

**bash:**
```bash
python3 - "$R/root/data/jinn/auth.json" > "$R/tokens.txt" <<'PY'
import json, sys
d = json.load(open(sys.argv[1]))
for a in d["accounts"].values():
    for k in ("access_token", "refresh_token", "id_token"):
        print(a[k])
PY
wc -l < "$R/tokens.txt"    # must be 3 x accounts, NOT 0
while read -r tok; do grep -c "${tok:0:16}" "$R/jinn.log"; done < "$R/tokens.txt"    # every line must be 0
rm "$R/tokens.txt"
```

If 5c already cleared the account there are no tokens left; the log is safe as is.

**Send:** the terminal's one-line error, `$R\jinn.log` / `$R/jinn.log` in full, and any `--dump-requests` files. Never send `auth.json`.
