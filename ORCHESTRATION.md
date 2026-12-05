# Orchestration profile

Settings for running several tasks with agents (the `orchestrate` skill). The procedure is generic; this file and the
documents it names override it.

| Key | Value |
|---|---|
| Procedure | generic |
| Plans | `TODO.md`, one `###` section per plan, its phases as `####` subsections. Task IDs are a section prefix chosen when the table is written, then phase and item: `W1.1` is the first task of phase 1 of *A WASM demo with Ratzilla*. |
| Task table | One table per orchestrated `TODO.md` section, directly under its heading, with the columns ID, Title, Depends on, Model, Full CI, Marks. The checklist below the table is the specification. |
| Exit task | `exit` in the Marks column; never started unless named. |
| User-run tasks | `user: <what to do>` in the Marks column, e.g. the live terminal checks ("Run the view: …"); left out and reported. |
| Status files | `TODO.md`, edited only by the orchestrator. A task is done when its checklist items are `[x]` with what was observed, its row's Marks says `done <commit>`, and anything left open is a new `[ ]` item. |
| Pre-assigned IDs | none. There is no decision log; decisions are recorded in the plan section as "Decisions taken before the work:". A task that may need one is marked `decision: <the question>` and the orchestrator asks the user before the run. |
| Docs agents update | `README.md` when flags, keys, files or limits change; `HELP_TEXT`, `FLAGS` and the usage line in `src/main.rs` for flags; the view's help popup for keys. In the task's commit. Not `TODO.md`. |
| Brief reading list | `AGENTS.md`, this file's "Task specification", the task's `TODO.md` section, `README.md` "Develop". |
| Quick CI | `cargo fmt --check && cargo test --locked`; about 20 s from a cold build. |
| Full CI | `cargo fmt --check && cargo clippy --locked --all-targets -- -D warnings && cargo test --locked`; about 40 s from a cold build. Run by the orchestrator per batch and before each merge into `master`; required by the task when Full CI is `yes`. Linux, Windows and macOS only run in GitHub CI after a push. Once W1 lands, also `cargo build --lib --target wasm32-unknown-unknown`. |
| CI isolation | Each worktree has its own `target/`. Tests put temp directories under the system temp dir with the process ID in the name, and test servers bind to port 0, so parallel runs do not share state (read from the tests, not tested under load). |
| Max agents | 3 |
| Agent rules | No push, tags, `sudo`, `--no-verify`, per-repo `core.hooksPath`, or bare `git stash`. No local paths, user names, key names or machine details in tracked files or commit messages. No edits to `TODO.md`: findings go in the final report. No live ESI runs unless the task asks for one; tests use the local test servers and fixtures. Writing follows `AGENTS.md` "Language"; numbers are checked against the code or a run. |
| Commit | Subject is an imperative sentence without a prefix (e.g. "Add --single-thread to run on tokio's current-thread runtime"); a body of bullets for larger changes; trailer `Co-Authored-By`. One commit per task. The orchestrator commits only after the user agrees in a dialog (`AGENTS.md`), unrelated changes kept apart. |
| Integration target | `master`, task by task once full CI passes and the user agrees to the commit. Pushing only with the user's agreement. |
| Merge rules | `TODO.md` is written only by the orchestrator, so it does not conflict. `FLAGS`, `HELP_TEXT` and README lists: union, in the existing order. `Cargo.toml` and `Cargo.lock`: union of dependencies, then `cargo build` to settle the lock file. |
| Review focus | `src/tui/mod.rs` (the view's loop, run identity, file writes), `src/tui/app.rs` (keys and state), `src/esi/mod.rs` (client, cache, rate limiting), `src/tasks/mod.rs` (the task pool), `Cargo.toml` features by target, and the fixed-size render tests in `src/tui/ui/tests.rs`. |
| Security reviews | `security` in the Marks column. No threat model is written: the program reads public ESI and the static data archive and writes only its own cache, data and config directories; the WASM demo adds a public page. Reports go into the task's `TODO.md` section. Reviewers and verifier on Fable at `high`. |
| Hygiene | Temp directories named `eve_lpstore_*` in the system temp dir that failed tests leave; agent worktrees and their `target/` directories once merged. Tests never use the real cache or data directories. |
| Not met | P1: no section has a task table yet; `orchestrate` writes the table and fills T1–T9 for the tasks of a run. P7: no models assigned; the orchestrator suggests one per task when it plans the waves. P3 partly: the cross-platform check runs only after a push. |

## Task specification

Every new or changed task meets this before `orchestrate` runs it. `orchestrate` checks it for each task in scope and
leaves out a task that still lacks a required field.

| # | Field | Required | Where and how it is written in this project |
|---|---|---|---|
| T1 | ID and title | yes | The section's task table, ID and Title columns. |
| T2 | Depends on: task IDs, or "none" | yes | The Depends on column. |
| T3 | Specification: what to build and why, the decisions it follows | yes | The checklist items under the task's `####` phase, and the section's "Decisions taken before the work". |
| T4 | Acceptance: the tests and scenarios that must pass, and the tests the task adds | yes | A checklist item starting "Tests:" in the task's phase. |
| T5 | Areas touched: modules, files or shared code it changes | yes | Named in the checklist items, as file paths. |
| T6 | Size: fits one agent, or the parts it is split into | yes | One row per agent-sized task; a phase too large for one agent gets several rows. |
| T7 | Model and effort suited to its complexity | recommended | The Model column, e.g. `sonnet/medium`, `opus/high`. |
| T8 | Marks: exit task, user-run (and what the user does), needs from the user, full CI, security review | when they apply | Marks column, separated by semicolons: `exit`, `user: <what to do>`, `needs: <what>`, `security`; the Full CI column `yes` or `no`. |
| T9 | Whether it may need a new decision (an ID is then pre-assigned) | yes | `decision: <the question>` or `decision: none` in the Marks column. The user is asked any question before the run. |
