# 001 — Animate the start of reply streaming

- **Status**: Implemented
- **Commit**: unavailable (`git rev-parse --short HEAD` reports this checkout has no Git metadata)
- **Severity**: MEDIUM
- **Category**: Missed opportunity — state indication
- **Estimated scope**: Three Rust UI files; no dependency or data changes

## Problem

`src/ui/render/transcript.rs:115` shows `Thinking…` while the pending answer is empty. Once text arrives, the status vanishes even though the reply is still generating.

```rust
if status == "pending" && empty {
    content = content.child(sub("Thinking…", p));
} else if status == "interrupted" {
    content = content.child(sub("Stopped", p).text_color(p.attention));
} else if status == "failed" {
    content = content.child(sub("Reply failed", p).text_color(p.danger));
}
```

`src/ui/render/transcript.rs:54` explicitly sets `.stream_fade(false)`. Preserve it: the reader should see each chunk immediately, not watch a typewriter effect catch up.

## Target

- Keep static `Thinking…` before visible text. When the first nonempty chunk reaches the active assistant message, show `Generating…` with a **6 logical px** accent dot next to the assistant name. Keep the label and dot steady after entry, until generation finishes or is suspended for approval. The label is immediately readable; its dot is decorative, not an additional accessibility announcement.
- The dot alone fades **0.45 → 1.0 opacity** over **100 ms**, using GPUI `ease_out_quint()` (quintic ease-out, `1 − (1 − t)^5`). No movement, delay, exit animation, bounce, or repeat. With Reduced motion on, draw the dot at full opacity from the start.
- Show the badge only for the viewed chat’s exact pending assistant answer, with nonempty content, no outstanding approval, and a non-cancelled turn. Leave backgrounds, voice-call UI, approval text, terminal statuses, and the Stop button unchanged.

## Repo conventions to follow

- Native Rust + GPUI Kit. Reuse `.with_animation(..., Animation::new(...).with_easing(ease_out_quint()), ...)` and `.opacity(...)` from `src/ui/render/onboarding.rs:221-225`. `stitch_ai_app/kai_design_system.md:215-226` specifies 100 ms state feedback and no loops or bounce on text responses.
- Reuse the 6 px accent marker style in `src/ui/render.rs:310-315` and the `reduced_motion` setting applied in `src/ui/mod.rs:483-494`. Also honor the toolkit’s effective reduced-motion flag if available; no new preference or settings changes.

## Steps

1. `src/ui/mod.rs` and `src/ui/turn.rs`: add `first_text_at: Option<std::time::Instant>` to `Active`, initialize it to `None`, and set it once at the first nonempty `chat::Event::Delta` applied to the committed answer. Assign it inside the existing `(Some(a), Some(v))` branch before `v.replace_reply(...)`. Keep it for the life of that turn; `Reset` must not re-arm it. Do not change batching, notification, persistence, or `replace_reply`.
2. `src/ui/render/transcript.rs`: use `Active.page`, `Active.answer`, `Active.approval`, and `Active.cancel.is_cancelled()` plus the current row’s role, origin, status, and content to gate the badge. Exclude `origin == "call"`. Add the badge to the assistant-name line, outside the Markdown `TextView`: assistant name truncates first at narrow widths; `Generating…` takes only its intrinsic width. Keep the existing `Thinking…`, `Stopped`, and `Reply failed` branches. Give the text a readable foreground; do not turn it into a live region updated per render.
3. Render the dot statically when reduced motion is enabled or its first-text timestamp is at least 100 ms old. Otherwise scope its GPUI animation to the message ID. Use elapsed time since `first_text_at` (clamped to 100 ms) to determine opacity, so chunk rerenders, approval resumes, and a row remounted after scrolling or switching chats cannot restart the fade. Do not add a timer or continuously invalidated UI entity. On completion, failure, Stop, or a pending approval, remove the badge immediately; the existing status/approval UI takes over.

## Boundaries

- Chat generation only. No sidebar, settings, onboarding, voice call, tool approval, SQLite, network, or stream rendering changes. No new dependencies.
- Do not animate Markdown, scroll, bubble size, or message insertion. No repeated pulse, per-token effect, or delayed first token.
- If the cited branches differ in the execution checkout, stop and report drift before applying the plan.

## Verification

- **Mechanical**: `cargo fmt --all --check`; `cargo clippy --locked --bin kohami -- -D warnings`; `cargo test --locked --bin kohami -- ui::render::transcript::tests` and `cargo test --locked --bin kohami -- chat::`. Expect formatting, lint, and focused tests to pass.
- **Feel check**: run `cargo run --locked --bin kohami` against a local model. Send a prompt with a noticeable first-token wait and a long answer. At 640×480 and 1100×760, confirm `Thinking…` stays static, first text is readable immediately, the dot fades once, the badge stays fixed during streaming, and the badge clears on completion. Use slow playback of a screen recording to distinguish one 100 ms fade from a restart on subsequent chunks.
- **Edge cases**: stop before and after text arrives; provoke a failed reply and retry; trigger a pending approval and resume it; scroll the generating row out and back; switch chats while generating and return after 100 ms; turn on Reduced motion and send again. Check for no stale badge, no replay, an immediate Stop response, preserved partial text and existing status, and a steady visible dot in reduced motion. Confirm the voice-call indication is unchanged.
- **Done when**: the streaming phase is unmistakable without animating the reply itself or delaying any input.

## Unsolved questions

None.
