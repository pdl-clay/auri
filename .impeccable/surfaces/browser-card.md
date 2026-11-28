---
version: 1
slug: "browser-card"
primary_target: "browser_card"
related_targets: []
---

# Surface brief

## Surface
The embedded browser card inside AURI's desktop canvas (`canvas/ui/src/browser_card.rs`).

## Audience
A solo developer supervising multiple coding agents. They already live in Chrome and expect
tabs, a back/forward/reload cluster, an omnibox that doubles as Google search, and a profile chip.
They are technical, impatient, and reading the page more than the chrome.

## Job
Look at the same page the agent is driving. Navigate by typing a URL or a search; switch between
open pages; change the emulated client; let the agent click/type/scroll. Stay on the canvas.

## Trust
The page is untrusted and live. Chromium is headless; the app is a frame around it. The user must
always be able to tell: which page is active, whether it is loading, whether the browser failed,
and which client profile is in effect.

## Constraints
- Native GPUI, Rust, no webview, no new frontend stack.
- The card is resizable to 240x200 and lives in a dark spatial canvas.
- The app's selection/connection gestures and card drag/resize must keep working.
- One live Chromium per card. Tabs are pages inside that card; the agent's commands act on the
  active tab.
- Frames are screencast JPEGs; the page letterboxes inside the card.
- Theme: Chrome dark chrome (#202124 tab strip, #35363a toolbar/active tab, #202124 omnibox,
  white page) with the app's 12/11 px type scale. Brass is reserved for the canvas selection.

## Philosophy
A working instrument dressed as Chrome: the tab strip and omnibox are the primary controls, the
page is the hero, and every secondary control (client profile, stop, close) sits where Chrome
would put it. Boring, legible, fast. No decorative motion; state is conveyed by the tab, the
omnibox, and the reload/stop button, not by a dashboard.
