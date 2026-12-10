# Noop Local

Noop's fully local app: an NSH client whose UI is TSX and whose state, settings, history and model calls live in a
Rust core inside the same process. There is no `noop` daemon, no Cloudflare Worker and no local HTTP server.

## What works

- A local conversation store (`messages.jsonl`) and settings (`settings.json`) under the platform's
  application-support directory. `NOOP_LOCAL_HOME` overrides the directory (the tests use it).
- Chat, Tasks, Routines and Settings screens; no command-line configuration.
- Providers called directly by the Rust core:
  - `anthropic` (Messages API, `x-api-key` and `anthropic-version`),
  - `openai` and any OpenAI-compatible endpoint (`/v1/chat/completions`),
  - `ollama` (`/api/chat`),
  - `claude-code` and `codex`, which run the matching CLI already logged in on this Mac and return its text.
- The API key is kept in `settings.json`, written with mode `0600` on Unix and only sent to the provider the owner
  chose. That request contains the conversation, memory and any tool/file output sent to the model; nothing else
  leaves the machine.
- A failed call or the unconfigured stub is stored as a note, not sent back to the model on the next turn.
- **Tools** the model asks for with a fenced `tool` block: `read_file`, `list_files` (run at once), `write_file`,
  `run_shell` and `open_pull_request` (wait for the owner's approval). File-tool paths are confined to the workspace, including through `..`
  and symlinks; tool output is truncated. The approval card shows the content that will be written, or the full shell
  command and its working directory. `run_shell` itself is not sandboxed: it runs with the owner's permissions, so the
  approval is the boundary. `open_pull_request` runs `gh pr create` in the workspace after approval and records the
  returned GitHub URL on the task, so the Tasks page shows a `PR #42` chip.
  Approvals and decisions share one waiting card: `ask_user` raises a question with two to six options and a
  recommendation, and `/approve` takes the chosen option or the owner's free text, which comes back as the tool result.
- A UI that follows `app/`'s shell: a two-column window with a sidebar for decisions, tasks and recent work, a
  conversation with avatars and day dividers, monospace code blocks, and grouped settings cards.
- **PR review inbox** (`prs.json`): `gh search prs --review-requested=@me` lists PRs waiting for the owner. Only a PR
  the owner explicitly takes over is written to `prs.json`; only those entries are polled, every 60 seconds while the
  app is open. A changed PR creates a task assigned to the chosen agent, so writes and shell commands still wait for
  local approval. Closing the app stops the timer; there is no daemon. A search box narrows the list by repo, number or title,
  and the title and the `repo#number` chip open the PR in the browser (watched rows too).
  What counts as a change is the head commit, the draft flag, the review decision, the merge state and the CI verdict —
  **not** `updatedAt`, so a comment cannot wake the agent. CI decides *when* it runs: while any check is still running the
  poller waits, and the transition to green or red is what wakes it. A PR whose head has not moved is not reviewed twice.
  The agent's job is a verdict, not a patch: it reads the diff, comments and checks, fixes only what needs fixing, and
  posts its findings with `pr_comment`. After the verdict the agent may call `merge_pull_request`: the owner
  decides on the card (`Merge now` runs it, `Hold` does not). Three guards hold it back — the repo list in Settings
  (`merge_repos`), the refusals (closed, a draft, conflicts, changes requested, branch protection, no checks, a
  check still running or red) and the pinned head — and they are enforced when the card is raised and again before
  `gh pr merge --match-head-commit`. A refused call never raises a card: the agent reads why and stops, and the
  poller wakes it when CI changes. Approving and requesting changes have no tool at all. An approval waiting on
  one PR's task holds back that watch only, not every watch.
- **YouTrack tickets**: the Tickets screen lists the unresolved tickets assigned to the owner (`/tickets/inbox`), with the
  actionable ones (`1. Open`, `2.1 In Progress`) first. Taking one over creates a task for the picked agent with a fixed
  step-by-step prompt (read the ticket, pick the repo, branch, implement, PR, comment, move to Code Review). The model
  reads tickets with `youtrack_issue` / `youtrack_search` at once; `youtrack_comment` and `youtrack_state` wait for the
  owner's approval. The token comes from Settings or `YOUTRACK_TOKEN` and never appears in errors or tool output. A search
  box narrows the list by id, title, state or project; a title opens the ticket in the browser.
- **Tasks** (`T-0001`, …) recorded for every message, with `active` / `waiting` / `done` / `failed`; **approvals**
  (`P-…`) shown in the chat. The Tasks page shows the waiting status. A failed task has a **Retry** button that sends
  its message again as a new task. On startup, tasks left `active` (or waiting without an approval) are marked failed
  with a note, so an interrupted run can be retried instead of staying stuck.
- While an approval is pending, new messages, routine runs and retries are blocked: there is one approval slot, and a
  second request must not overwrite it.
- **Long-term memory** (`memory.md`): owner-edited notes sent to the model as reference with each request, never to a
  Worker. It is capped at 12,000 characters.
- **Routines** (`routines.json`): saved prompts the owner runs by hand. Running one sends it as a normal message, so it
  creates a task and goes through the same agent and approvals. There is no background scheduler.

## Run

```sh
nsh run                 # this machine (macOS first)
nsh check               # Rust crate + TypeScript
bash test.sh             # isolated store, one test file at a time
```

`test.sh` also runs the Rust unit tests: **94 tests** (73 Rust + 21 UI). `App.test.tsx`, `Local.test.tsx`, `Provider.test.tsx`,
`Agent.test.tsx`, `Memory.test.tsx`, `Routine.test.tsx`, `Retry.test.tsx`, `Clear.test.tsx`, `Pr.test.tsx`, `Tickets.test.tsx`, `Pending.test.tsx`,
`Decision.test.tsx` and `Merge.test.tsx` drive the real UI with the headless runner's network stub, so no API key or external
network is needed. (`nsh test` without `-j 1` runs files in parallel; they share one Rust store, so use the script or `-j 1`.)
Its fake `gh` answers `pr view` with `GH_FAKE_CHECKS` / `GH_FAKE_STATE` when set, else with `<data dir>/gh-fake/checks.json`
and `state` when a test wrote them, and appends every `pr merge` call to `GH_FAKE_LOG`; `Merge.test.tsx` uses those to hand
the agent a green or a red PR and to check the merge it ran.

The crate builds against `nsh-core` 0.9.0, the version of the NSH on this machine (`nsh --version`); CI pins the same
one. After upgrading NSH, bump `nsh-core` in `ext/noop-core/Cargo.toml` and `NSH_VERSION` in the workflow. If `nsh test`
then says the crates "were described by" the old nsh, the old describe binary under `target/debug/` is being reused:
delete it and `.nsh/rust/description.json`, and the next run rebuilds both.
`package.sh` builds the runner unstripped (`CARGO_PROFILE_RUNNER_STRIP=false`): stripped proc-macro dylibs built for
the macOS 14 deployment target have a mis-aligned LINKEDIT string pool, which dyld on macOS 26+ refuses to load,
and the build then dies with a misleading `can't find crate` in some build script.

## Package (CI)

The Package workflow (`.github/workflows/package.yml`) builds an installable app on
macOS, Windows and Linux runners — `bash package.sh` on macOS, `nsh package --target` on the
other two — and uploads each build as an artifact. It runs on `v*` tags, pull requests and
manual dispatches; a plain push to `main` does not build.

A release is a tag matching `nsh.json`'s version: bump `version` there, tag `v<version>` and
push. The workflow checks the tag against `nsh.json` first, and the release job then publishes
all three platform builds (the macOS zip and tarball, the Windows zip, the Linux tarball) to a
GitHub Release with generated notes. macOS builds are ad-hoc signed; pass `SIGN` and
`NOTARY_PROFILE` to `package.sh` for a Developer ID build.

## Layout
```text
App.tsx                    chat, tasks, routines and settings UI
ext/noop-core/src/lib.rs   local store, memory, routines, tasks, approvals, agent loop
ext/noop-core/src/providers.rs  Anthropic / OpenAI-compatible / Ollama / Claude Code / Codex
ext/noop-core/src/github.rs     gh inbox, PR snapshots, change fingerprints
ext/noop-core/src/youtrack.rs   YouTrack inbox, issue reads, comments, state changes
ext/noop-core/src/tools.rs      tool protocol, sandbox, file and shell tools
nsh.json                   app metadata, theme, network capability
```

## Data

- macOS: `~/Library/Application Support/NoopLocal/`
- Linux: `$XDG_DATA_HOME/noop-local/` or `~/.local/share/noop-local/`
- Windows: `%APPDATA%\NoopLocal\`

`messages.jsonl` is append-only; `settings.json`, `tasks.json`, `pending.json`, `prs.json`, `routines.json` and `memory.md` are
replaced atomically. They are restricted to the owner on Unix.

Clearing the chat asks for confirmation, then removes `messages.jsonl`, `tasks.json` and `pending.json`. Memory,
routines, settings and PR watches are kept: stop a watch on the PR page instead. The confirmation says this
explicitly; there is no undo.

## Not yet

- Streaming responses: NSH's Rust `fetch` returns a whole body, so the UI shows a busy state.
- Background routines and local notifications: without a daemon, a routine only runs when the owner presses Run.
- A shell timeout: a hung command keeps the agent busy until the app restarts. The Claude Code / Codex and `gh` calls
  have no timeout either.
- Attachments and optional multi-device sync.
- GitHub webhooks or a daemon: PR watches poll only while Noop Local is open. `gh` must be logged in, and the
  `review-requested` search only sees repositories that account can access.
- Automatic branch creation or pushing for `open_pull_request`: the branch must already exist and `gh` must be logged
  in. The tool only creates the pull request after approval.
- Signed and notarized release builds: the ad-hoc macOS package and its archive have been built and their signature
  verified; Developer ID signing and notarization still need credentials and have not been tested.
- Self-updates: needs a signed update feed and key, so no `updater` source is configured yet.

## Security boundary

`read_file` and `list_files` run without approval and send their contents to the provider. Choose the workspace
carefully: if it contains `.env`, SSH keys or the app's own data directory, the model can read them. `run_shell` is not
sandboxed; its approval card shows the command and cwd, but the command can still reach files outside the workspace.
The API key is stored in `settings.json` in plain text (mode `0600`), not in the system keychain.
The YouTrack token is stored the same way in `settings.json` (plain text, mode `0600`); when the setting is empty, the
`YOUTRACK_TOKEN` environment variable is read instead. Ticket text and comments the agent reads go to the configured
provider, like any other tool output; `youtrack_comment` and `youtrack_state` changes wait for the owner's approval.
`claude-code` and `codex` use the CLI's own login and settings; the local app does not store their credentials, and the
prompt is sent by the CLI. They are invoked with tools disabled/read-only so file writes and shell commands still go
through local approvals. A watched PR sends its title, URL and diff/comments (when the agent reads them) through the
same provider or CLI. `gh` uses the owner's login; the inbox and PR polls make read-only GitHub requests, and
`open_pull_request` uses the workspace's git remote.
Merging (`merge_pull_request`) never happens without the owner's click on the card and never outside the
repositories listed in Settings → Merging (`merge_repos`); an empty list means the agent reviews only. Even then
the merge is refused unless the PR is open, not a draft, free of conflicts and requested changes, unblocked by
branch protection and green on every check, and it is pinned to the head the agent reviewed, so a later push
makes `gh` refuse it.

The Rust request API is the seam where the next parts land.
