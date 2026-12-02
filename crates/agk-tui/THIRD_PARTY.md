# OpenAI Codex TUI

The Rust files in `src/upstream/` derive from OpenAI Codex revision
[6aaac694803004a63c6f393d153c96d22521a6b9](https://github.com/openai/codex/commit/6aaac694803004a63c6f393d153c96d22521a6b9).

| AGK file | Upstream path under `codex-rs/tui/src/` |
| --- | --- |
| `markdown_stream.rs` | `markdown_stream.rs` |
| `paste_burst.rs` | `bottom_pane/paste_burst.rs` |
| `width.rs` | `width.rs` |
| `owned_layout.rs` | `app/owned_transcript.rs`, `history_cell/session.rs`, `bottom_pane/chat_composer.rs`, `style.rs` |
| `footer_hint.rs` | `footer_hint.rs` |
| `line_utils.rs` | `render/line_utils.rs` |
| `wrapping.rs` | `wrapping.rs` |
| `sanitize.rs` | `history_cell/messages.rs` |

AGK uses the Markdown stream collector with its ACP transcript. The adaptation
removes Codex-specific rendering tests and raw-delta tracing. The display-width
helper and the paste detector are used in the AGK composer. The owned
transcript layout and composer rendering are adapted to use AGK state and
Ratatui's frame. History text uses Codex's line and span helpers with AGK's
Markdown and ACP data.

See [CODEX-LICENSE](CODEX-LICENSE) and [CODEX-NOTICE](CODEX-NOTICE).

## Kitty

`assets/kitty.txt` maps the pixel grid of Agenkitty's canonical loaf SVG to
ASCII characters. Its source is
`crates/agenkitty/assets/kitty/kitty.svg` in the Agenkitty repository at
`d4fb0b442d98cf16a1ecd53b5a98e12f90004029`.
