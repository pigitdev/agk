# OpenAI Codex TUI

The Rust files in `src/upstream/` derive from OpenAI Codex revision
[6aaac694803004a63c6f393d153c96d22521a6b9](https://github.com/openai/codex/commit/6aaac694803004a63c6f393d153c96d22521a6b9).

| AGK file | Upstream path under `codex-rs/tui/src/` |
| --- | --- |
| `markdown_stream.rs` | `markdown_stream.rs` |
| `paste_burst.rs` | `bottom_pane/paste_burst.rs` |
| `width.rs` | `width.rs` |
| `owned_layout.rs` | `app/owned_transcript.rs`, `history_cell/session.rs`, `bottom_pane/chat_composer.rs`, `bottom_pane/chat_composer/composer_layout.rs`, `style.rs` |
| `footer_hint.rs` | `footer_hint.rs` |
| `line_utils.rs` | `render/line_utils.rs` |
| `wrapping.rs` | `wrapping.rs` |
| `sanitize.rs` | `history_cell/messages.rs` |

| AGK file under `src/` | Upstream path under `codex-rs/tui/src/` |
| --- | --- |
| `composer_rows.rs` | `bottom_pane/textarea.rs`, `bottom_pane/textarea/wrapping.rs` |
| `markdown.rs` | `markdown_render.rs` |
| `highlight.rs` | `render/highlight.rs` |

AGK uses the Markdown stream collector with its ACP transcript. The adaptation
removes Codex-specific rendering tests and raw-delta tracing. The display-width
helper and the paste detector are used in the AGK composer. The owned
transcript layout and composer rendering are adapted to use AGK state and
Ratatui's frame. History text uses Codex's line and span helpers with AGK's
Markdown and ACP data.

The composer and transcript also follow the prompt and session layout from
OpenCode revision [babe1456d882f9551a91a6a844f6d4283e601cc7](https://github.com/anomalyco/opencode/commit/babe1456d882f9551a91a6a844f6d4283e601cc7).
The references are
[the prompt](https://github.com/anomalyco/opencode/blob/babe1456d882f9551a91a6a844f6d4283e601cc7/packages/tui/src/component/prompt/index.tsx),
[the session](https://github.com/anomalyco/opencode/blob/babe1456d882f9551a91a6a844f6d4283e601cc7/packages/tui/src/routes/session/index.tsx), and
[the message parts](https://github.com/anomalyco/opencode/blob/babe1456d882f9551a91a6a844f6d4283e601cc7/packages/tui/src/routes/session/message-parts.tsx).
AGK implements these behaviors in Rust with Ratatui.

See [CODEX-LICENSE](CODEX-LICENSE) and [CODEX-NOTICE](CODEX-NOTICE).

## Kitty

`assets/kitty.txt` maps the pixel grid of Agenkitty's canonical loaf SVG to
ASCII characters. Its source is
`crates/agenkitty/assets/kitty/kitty.svg` in the Agenkitty repository at
`d4fb0b442d98cf16a1ecd53b5a98e12f90004029`.
