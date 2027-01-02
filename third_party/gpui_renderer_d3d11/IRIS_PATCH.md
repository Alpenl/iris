# Iris Vendored Patch — `gpui_renderer_d3d11`

This directory holds a minimal vendored copy of `gpui_renderer_d3d11` wired via `[patch.crates-io]` in the workspace root `Cargo.toml`.

## Upstream Base

- **Crate:** `gpui_renderer_d3d11`
- **Version:** `0.3.0` (crates.io release matching workspace `gpui = "=0.3.0"` and `gpui_platform_windows = "=0.3.0"`)
- **Upstream repository:** `https://github.com/zed-industries/gpui`
- **Introduced in Iris commit:** `8c7481ae` (`fix(player): compose Windows media and controls in one window`)

## Exact Deltas

1. **DirectComposition upper-layer target (`src/directx_renderer.rs`)**:
   Switches `CreateTargetForHwnd(hwnd, false)` to `CreateTargetForHwnd(hwnd, true)` so GPUI composites above Iris's lower native media target on the same `HWND`.
2. **Device-lost recovery safety (`src/directx_devices.rs`, `src/directx_renderer.rs`)**:
   Stores `disable_direct_composition` immutably inside `directx_devices::recovery::RecoveryState` so a transient failure on the first recovery attempt after releasing old targets never permanently disables DirectComposition (`topmost = true`) on subsequent retries; keeps `skip_draws = true` (refusing `mark_drawable()` while GPU resources are absent) and converts `.expect`/`.unwrap` in `pre_draw`/`present`/`DirectComposition::new` to fallible `Result` errors so failed recovery never panics on later frames.

All other files (`Cargo.toml`, `build.rs`, `src/gpui_renderer_d3d11.rs`, `src/directx_atlas.rs`, `src/shaders.hlsl`, `LICENSE-APACHE`, `NOTICE`) are unmodified from upstream `gpui_renderer_d3d11 0.3.0`.

## Why This Patch Is Required

DirectComposition allows at most two composition targets per `HWND`: one lower target (`topmost = false`) and one upper target (`topmost = true`). The `topmost` flag orders those two visual trees *within* the single window and does **not** make the HWND desktop-topmost (`HWND_TOPMOST`).

Iris composes Windows video and native photos on the same `HWND` as GPUI's transparent chrome (`crates/iris/src/video/windows.rs`, which binds the lower target with `CreateTargetForHwnd(top_hwnd, false)`). Upstream `gpui_renderer_d3d11 0.3.0` hardcodes `topmost = false`, which collides with Iris's media target and prevents GPUI controls/overlays from compositing above the native D3D11/DirectComposition media surface. Switching GPUI's target to `topmost = true` eliminates the need for a separate `WS_POPUP` underlay window, desktop-switch polling, and Win32 Z-order tracking.

## Sync Rule & Upstream Exit Condition

- **Version sync:** Whenever workspace `gpui` / `gpui_platform_windows` is upgraded past `0.3.0`, this directory MUST be refreshed from the matching upstream `gpui_renderer_d3d11` crate version before re-applying the 1-line diff (do not let `third_party/gpui_renderer_d3d11/Cargo.toml` drift from the pinned `gpui` version).
- **Exit condition:** Delete `third_party/gpui_renderer_d3d11/` and remove `[patch.crates-io]` from root `Cargo.toml` as soon as upstream `gpui` / `gpui_renderer_d3d11` exposes a supported option to create its DirectComposition target with `topmost = true` (or accepts a caller-provided target/visual hook for underlaid media surfaces).
