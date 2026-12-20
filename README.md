# Mneme

Spaced repetition (FSRS-4.5) and org-style Markdown task manager for an OKF v0.3 wiki (`~/wiki`), built with a pure functional Rust core, a native Tern Surface Protocol TUI (`tern-sdk`), and a Tern 1.0 plugin.

## Vault schema (v1, Obsidian-Sync-safe)

- `decks/<id>.json` — Versioned card decks (`schema: 1`, stable `<deck>/<slug>` card IDs, `concept` / `code` / `cloze` / `review` kinds, optional code block and source reference).
- `reviews/<host>-YYYY-MM.jsonl` — Immutable, append-only review and undo events (`op: "review" | "undo"`). Because each host appends only to its own monthly file, Obsidian Sync never hits SQLite merge conflicts. Current card states are derived deterministically by folding all review logs.
- `investigations/`, `projects/`, `interests/`, `concepts/`, and `now.md` — Scanned for standard Markdown checkboxes (`- [ ]` / `- [x]`) with optional org keywords (`TODO`, `NEXT`, `WAITING`, `DONE`, `CANCELLED`), `@due(YYYY-MM-DD)`, `[#A]`/`@prio(A)`, and `#tags`.

## Usage

```sh
nix build            # result/bin/mneme and result/share/tern/plugins/mneme
nix develop -c cargo build --release
nix develop -c cargo run --release -- install
mneme            # open Tern TUI (falls back to plain text outside Tern)
mneme status
mneme decks
mneme tasks
mneme validate
```
