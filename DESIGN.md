# Kohami chat workspace

Scope: the chat home, its header and composer, and the menus and pickers they open. Keep the conversation visually dominant. Use the existing GPUI Kit controls.

## Kohami themes

Use Pleat’s ink plum and lime together for primary actions, reversing them on the midnight canvas in Dark. Keep lilac on the paper surfaces: selected conversations and user messages have folded corners that echo Pleat’s ears. The welcome illustration pairs Pleat with two folded paper planes. System follows the device’s appearance using this pair. Mocha, Latte and Frappé remain available in Settings → Appearance.

## Menus and pickers

- Use **12 logical px** of panel padding, **8 px** between search and results, and **4 px** between rows. Align labels to a shared edge; use an **8 px** gap between icons and labels.
- Rows are at least **36 px** high, with **12 px** horizontal and **8 px** vertical padding. Let multiline rows grow. The results region scrolls independently; keep search visible.
- Give the model picker **360 px** of width. The header can abbreviate a model name, but picker rows must show the full name, including long unbroken IDs. Reserve a trailing slot for the selection check so text does not shift when selected. Model selection exposes search and model choice only.
- Menu, search, empty, and no-match states should share the same spacing. Use the toolkit’s focus, pressed, and selected styles. Selected rows keep a tinted background when the pointer leaves, plus a checkmark or explicit **On** label.

## Composer

- **Send** uses an up arrow; **Stop reply** uses a square in the same position while generating. Keep both icon-only with accessible names and tooltips. Keep attachment, dictation, and call actions quiet and labeled. Enter sends; Shift+Enter inserts a line break.
- Keep the action row compact: 32 px controls, including the primary button. Keep transcript line height relative to text size.

## Review at 640 × 480 and 1100 × 760

Open each chat picker. Filter models to no matches, then select between two long names that share a prefix. Check that both full names are readable, the checkmark stays aligned, and keyboard focus is visible. Check an empty draft, a multiline draft, and a reply in progress. The composer and the stop action must stay reachable without horizontal scrolling.
