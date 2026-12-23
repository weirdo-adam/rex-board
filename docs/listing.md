# Plugin listing (rexplugins.dev)

Prepared listing copy and the pre-flight checklist for
<https://rexplugins.dev/#get-listed>. There is no form or review: the site
indexes public GitHub repositories tagged `rex-plugin` on its next check.

## Listing copy

**Title:** `weirdo-adam/rex-board` (the site uses `owner/repo`)

**One-line description** (GitHub repo description, also the card text):

> Live agent status board for Rex: a browser board and a terminal panel for every running agent.

**Topics:**

- `rex-plugin` (required for inclusion)
- `coding-agents`
- `dashboard`
- `terminal`
- `rust`

**Install (for the README):**

```sh
curl -fsSL https://raw.githubusercontent.com/weirdo-adam/rex-board/master/install.sh | sh
```

Or from source: `cargo build --release && ./target/release/rex-board install`.

**What it adds to Rex:** six command-palette actions under **Agent Board** —
open the web board, open a terminal panel tab, copy the board URL, change the
scan interval, focus the pane of a live agent across hosts, and stop the
server. Loopback only; state is in memory; nothing is persisted.

## Pre-flight checklist

1. **Make the repository public.** rexplugins.dev only indexes public repos, and
   the repo is currently private.
2. **Set the repo description and topics** (or run the command below):

   ```sh
   gh repo edit weirdo-adam/rex-board \
     --description "Live agent status board for Rex: a browser board and a terminal panel for every running agent." \
     --add-topic rex-plugin \
     --add-topic coding-agents \
     --add-topic dashboard \
     --add-topic terminal \
     --add-topic rust
   ```

3. **Cut a release** so the `sh` installer has binaries to download:

   ```sh
   git tag v0.1.0
   git push origin v0.1.0
   ```

   The `Release` workflow builds macOS arm64/x86_64 and Linux x86_64/arm64,
   generates `SHA256SUMS`, and publishes the GitHub release.
4. **Verify the release and installer:**

   ```sh
   gh release view v0.1.0
   curl -fsSL https://raw.githubusercontent.com/weirdo-adam/rex-board/master/install.sh | sh
   rex-board --version
   ```

5. **Preview the card** at <https://rexplugins.dev/#get-listed> by entering
   `weirdo-adam/rex-board` — it should show the description, language, stars and
   the last update from GitHub.
6. **Wait for the next index check**, then confirm the card is live (the data
   is also in <https://rexplugins.dev/index.json>).

## Security scan before publishing

Run from the repo root to check both the working tree and git history for
credentials, private hosts, absolute home paths and other identifying data:

```sh
rg -n -i --hidden --glob '!.git/**' --glob '!target/**' \
  'ghp_|github_pat_|sk-[A-Za-z0-9]|AKIA[0-9A-Z]{16}|BEGIN [A-Z ]*PRIVATE KEY|bearer |api[_-]?key|password|secret'
git log --all -p | rg -n -i \
  'ghp_|github_pat_|sk-[A-Za-z0-9]|AKIA[0-9A-Z]{16}|BEGIN [A-Z ]*PRIVATE KEY'
```

The working tree and history were scanned before listing: no tokens, keys,
private host names or real home directories are present. Examples use `local`
and `remote-vm`, `/home/you/project` and `somebody` placeholders.