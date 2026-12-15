# 002 — Make chat history hideable from the header

- **Status**: Implemented
- **Commit**: unavailable (checkout has no Git metadata)
- **Severity**: MEDIUM
- **Category**: Discoverability; preserve instant state changes
- **Estimated scope**: One Rust UI file

## Problem

`src/ui/render.rs:261-270` omits the header toggle when the wide sidebar is visible. Ctrl+B hides it, but there is no visible mouse control to do so.

```rust
.when(compact || !show_rail, |r| {
    r.child(
        icon(
            "toggle-history",
            "icons/panel-left.svg",
            "Toggle chat history",
        )
        .on_click(cx.listener(|s, _, w, c| s.toggle_history(w, c))),
    )
})
```

## Target

Keep the same 32 × 32 logical px button before the chat title in both wide states. Use `Hide chat history` while open and `Show chat history` while closed for the accessible name and tooltip. Report expanded state from `show_rail`. Layout changes immediately (0 ms); no slide or width animation on clicks or Ctrl+B.

## Repo conventions to follow

Use `icon(...)` from `src/ui/render.rs:23-29` for accessible names and tooltips. Use `.aria_expanded(...)` like the model trigger at `src/ui/render.rs:306`. `src/ui/controls.rs:4-11` already selects the correct sidebar state; `src/ui/mod.rs:46` binds Ctrl+B.

## Steps

1. In `src/ui/render.rs`, replace the conditional header child with an unconditional `icon("toggle-history", "icons/panel-left.svg", if show_rail { "Hide chat history" } else { "Show chat history" })`. Apply `.size(px(32.)).aria_expanded(show_rail)` and keep the existing `toggle_history` callback. Keep the ID stable so the control does not unmount on a wide toggle.
2. Leave the existing `< 820px` compact overlay and its backdrop/Escape dismissal unchanged. Leave sizing, initial visibility, and session-only state unchanged.

## Boundaries

Chat header only. No settings, dependencies, persistence, new shortcuts, or sidebar animation. If the cited header differs in the execution checkout, stop and report drift.

## Verification

- **Mechanical**: `cargo fmt --all --check`; `cargo clippy --locked --bin kohami -- -D warnings`.
- **Feel check**: `cargo run --locked --bin kohami`. At 1100×760, start with history visible, click Hide, then Show. Tab to the button and activate it twice; verify visible focus, action names, and no animated reflow. Toggle with Ctrl+B. Confirm the selected chat and unsent draft stay intact.
- **Edge cases**: At 640×480, open history from the header, dismiss via the backdrop and Escape, and check Ctrl+B. Resize across 820 px; check that the header button reflects the active layout, long titles truncate, and the composer stays reachable.
- **Done when**: the wide sidebar can be hidden and restored without a shortcut, and compact behavior is unchanged.

## Unsolved questions

None.
