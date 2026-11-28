# AURI

**What it is.** A native desktop canvas where each card is a live unit of work: a terminal
running a coding agent, an agent chat, a note, or a web page. The user is the operator of
a small fleet of agents and sees all of it at once on one spatial surface.

**Who it is for.** One developer working with several AI coding agents on the same machine.
They are comfortable with terminals and browsers, but the canvas removes the window
juggling. They expect Chrome-grade affordances when a browser is embedded.

**The browser card's job.** Let a human *and* the agent look at the same live web page:
navigate, click, type, scroll, screenshot. The page is a first-class canvas card, not a
separate browser window. The agent drives it through the `auri` CLI; the human drives it
with the mouse and keyboard.

**Operating context.** Linux, Wayland, native GPUI app, no webview. Chromium runs headless
and is streamed into the card. The CLI is the agent's only contract.

**Design constraints.**
- The card must read as a browser at a glance and as a Chrome window on inspection:
  tab strip, toolbar, omnibox, page. The user's existing Chrome muscle memory should transfer.
- The embedded chrome is dark (Chrome dark theme), the page is the page. The card's selection
  border remains the app's language (brass), not Chrome blue.
- The client (desktop / phone / tablet) is a persistent device profile, applied to the live page.
- No generic AI-card look: no purple gradients, no glassmorphism, no marketing copy.
- Everything drawn in GPUI; no web UI, no new frontend dependency.

**Out of scope.** A general-purpose browser: bookmarks, extensions, downloads, password manager,
tab reordering, and side-by-side split view.
