# Installation animation

DropInstall uses a native GTK4 `DrawingArea` and Cairo to render a small,
accent-colored dotted sphere. The compact lattice is built once per page. Each
frame projects its points and varies their size and opacity with depth. A soft
meridian travels around the active orb; there is no glow, browser runtime or
animation asset to load. GTK draws in logical pixels, so the indicator remains
sharp at different display scales.

## Lifecycle

| Visual state | Trigger |
| --- | --- |
| Idle | The installation page appears and waits for its first installer step. |
| Working | A real `InstallEvent::Step` arrives. Further steps update the status text without restarting the animation. |
| Verifying | The UI receives an explicit compatibility-check event while resolving the native installer command or re-inspecting an AppImage before integration. The orb moves more slowly and narrows its traveling highlight. |
| Completed / Failed / Cancelled | A real `InstallEvent::Finished` stops the orb immediately. Existing result navigation shows the matching static icon and message, unless the user has chosen to skip successful results. |

The installer owns the step text, warnings, command output and final outcome.
The orb draws no progress percentage and does not interpret command output as
phases. Neither the native installer nor the AppImage integration currently
reports reliable numeric progress. The activity is therefore indeterminate.

Turning off animations, enabling Reduced Motion, or disabling animations through
GTK's desktop setting keeps the orb as a still image. The orb has no running
frame callback while unmapped or while GTK reports that its window is minimized.
It resumes from its previous pose when shown again. Result indicators are static
even when motion is allowed. The orb is decorative; installation status, logs,
Cancel and result text do not depend on it. While installation is active, the
navigation page disables Back shortcuts and gestures; the UI can still replace
it with the result when the operation finishes.

Run `cargo test --lib ui::orb::tests` for motion policy, rendering and lifecycle
coverage. The mapped-widget assertion requires a GTK display (a headless Wayland
compositor is sufficient); no test runs an installer or needs elevated access.

## Reference and license

- [Jakubantalik/thinking-orbs, `de85557`](https://github.com/Jakubantalik/thinking-orbs/tree/de85557ca220332586d070d8788c0e1d6e877a0d): the original `src/engine/lattice.ts` globe mode and `src/engine/core.ts` projection informed the native dotted lattice, depth shading and traveling meridian.
- [Schoolees/thinking-orbs, `a7f59de`](https://github.com/Schoolees/thinking-orbs/tree/a7f59de8f0a780e823653525f016caa421d82a46): the framework-free adaptation's lifecycle modes, motion preference and visibility handling were used as references. Its `NOTICE.md` credits Jakub Antalik for the original engine.

Both pinned snapshots carry the same MIT text (Copyright (c) 2026 Jakub
Antalik), preserved in [the Thinking Orbs license](licenses/thinking-orbs.MIT.txt).
No scripts from the references were executed, and no web source, images,
frameworks or other runtime dependencies were bundled.
