# OpenAI Codex TUI

The Rust files in `src/upstream/` derive from OpenAI Codex revision
[6aaac694803004a63c6f393d153c96d22521a6b9](https://github.com/openai/codex/commit/6aaac694803004a63c6f393d153c96d22521a6b9).

| AGK file | Upstream path under `codex-rs/tui/src/` |
| --- | --- |
| `markdown_stream.rs` | `markdown_stream.rs` |
| `paste_burst.rs` | `bottom_pane/paste_burst.rs` |
| `width.rs` | `width.rs` |

AGK uses the Markdown stream collector with its ACP transcript. The adaptation
removes Codex-specific rendering tests and raw-delta tracing. The display-width
helper and the paste detector are used in the AGK composer.

See [CODEX-LICENSE](CODEX-LICENSE) and [CODEX-NOTICE](CODEX-NOTICE).
