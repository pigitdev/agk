# OpenAI Codex TUI

AGK vendors Rust terminal rendering code from OpenAI Codex revision
[6aaac694803004a63c6f393d153c96d22521a6b9](https://github.com/openai/codex/commit/6aaac694803004a63c6f393d153c96d22521a6b9).

| AGK source under `src/` | Codex source under `codex-rs/tui/src/` |
| --- | --- |
| `upstream/owned_layout.rs` | `app/owned_transcript.rs`, `bottom_pane/chat_composer/composer_layout.rs`, `bottom_pane/chat_composer.rs`, `style.rs` |
| `upstream/textarea_wrapping.rs` | `bottom_pane/textarea/wrapping.rs`, `bottom_pane/textarea.rs` |
| `upstream/paste_burst.rs` | `bottom_pane/paste_burst.rs` |
| `upstream/markdown_render.rs` and its submodules | `markdown_render.rs`, `markdown_render/{list_spacing,table_key_value,task_lists}.rs` |
| `upstream/markdown_text_merge.rs` | `markdown_text_merge.rs` |
| `upstream/markdown_stream.rs` | `markdown_stream.rs` |
| `upstream/pager.rs` | `pager_overlay.rs`, `keymap.rs` |
| `upstream/summary_shimmer.rs` | `summary_shimmer.rs`, `status_indicator_widget.rs` |
| `upstream/diff_render.rs` | `diff_render.rs` |
| `upstream/width.rs`, `upstream/wrapping.rs` | `width.rs`, `wrapping.rs` |
| `upstream/line_utils.rs`, `upstream/footer_hint.rs` | `render/line_utils.rs`, `footer_hint.rs` |
| `transcript.rs`, `upstream/sanitize.rs` | `history_cell/messages.rs`, `transcript_view/disclosure.rs` |
| `highlight.rs`, `surface.rs` | `render/highlight.rs`, `color.rs` |

The vendored code uses AGK's ACP sessions, Ratatui buffers, theme detection,
and key routing. Markdown includes the upstream block, list, and responsive
table renderer, using AGK's embedded syntax themes. Link destinations are
displayed as text. Math and Mermaid fences remain source text. The transcript
includes the compact history, detailed pager, and disclosure of ACP file
changes. AGK computes the display hunks from the before-and-after snapshots
already delivered by ACP.

See [CODEX-LICENSE](CODEX-LICENSE) and [CODEX-NOTICE](CODEX-NOTICE).

## Kitty

`assets/kitty.txt` maps the pixel grid of Agenkitty's canonical loaf SVG to
ASCII characters. Its source is
`crates/agenkitty/assets/kitty/kitty.svg` in the Agenkitty repository at
`d4fb0b442d98cf16a1ecd53b5a98e12f90004029`.
