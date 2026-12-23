# OpenAI Codex TUI

Snout vendors Rust terminal rendering code from OpenAI Codex revision
[6aaac694803004a63c6f393d153c96d22521a6b9](https://github.com/openai/codex/commit/6aaac694803004a63c6f393d153c96d22521a6b9).

| Snout source under `src/` | Codex source under `codex-rs/tui/src/` |
| --- | --- |
| `app/layout.rs` | `app/owned_transcript.rs`, `bottom_pane/chat_composer/composer_layout.rs`, `bottom_pane/chat_composer.rs` |
| `composer/wrapping.rs` | `bottom_pane/textarea/wrapping.rs`, `bottom_pane/textarea.rs` |
| `composer/paste_burst.rs` | `bottom_pane/paste_burst.rs` |
| `transcript/markdown.rs` and its submodules | `markdown_render.rs`, `markdown_render/{list_spacing,table_key_value,task_lists}.rs` |
| `transcript/markdown/text_merge.rs` | `markdown_text_merge.rs` |
| `transcript/markdown/stream.rs` | `markdown_stream.rs` |
| `transcript/pager.rs` | `pager_overlay.rs`, `keymap.rs` |
| `app/status.rs` | `summary_shimmer.rs`, `status_indicator_widget.rs` |
| `transcript/diff/render.rs` | `diff_render.rs` |
| `text/width.rs`, `text/wrapping.rs` | `width.rs`, `wrapping.rs`, `diff_render.rs` |
| `text/lines.rs`, `app/footer_hint.rs` | `render/line_utils.rs`, `footer_hint.rs` |
| `transcript.rs`, `text/sanitize.rs` | `history_cell/messages.rs`, `transcript_view/disclosure.rs` |
| `transcript/highlight.rs`, `surface.rs` | `render/highlight.rs`, `color.rs`, `style.rs` |

The vendored code uses Snout's ACP sessions, Ratatui buffers, theme detection,
and key routing. Markdown includes the upstream block, list, and responsive
table renderer, using Snout's embedded syntax themes. Link destinations are
displayed as text. Math and Mermaid fences remain source text. The transcript
includes the compact history, detailed pager, and disclosure of ACP file
changes. Snout computes the display hunks from the before-and-after snapshots
already delivered by ACP.

The grouping and preview behavior follows Codex's
[activity groups](https://github.com/openai/codex/blob/main/codex-rs/tui/src/history_cell/activity_group.rs)
and [activity previews](https://github.com/openai/codex/blob/main/codex-rs/tui/src/history_cell/activity_preview.rs).

See [CODEX-LICENSE](CODEX-LICENSE) and [CODEX-NOTICE](CODEX-NOTICE).
