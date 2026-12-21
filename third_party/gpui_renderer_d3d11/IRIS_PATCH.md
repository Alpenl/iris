# Iris Vendored Patch — `gpui_renderer_d3d11`

This directory holds a minimal vendored copy of `gpui_renderer_d3d11` wired via `[patch.crates-io]` in the workspace root `Cargo.toml`.

## Upstream Base

- **Crate:** `gpui_renderer_d3d11`
- **Version:** `0.3.0` (crates.io release matching workspace `gpui = "=0.3.0"` and `gpui_platform_windows = "=0.3.0"`)
- **Upstream repository:** `https://github.com/zed-industries/gpui`
- **Introduced in Iris commit:** `8c7481ae` (`fix(player): compose Windows media and controls in one window`)

## Exact Delta (1 line)

Only a single boolean argument in `src/directx_renderer.rs` differs from upstream `gpui_renderer_d3d11 0.3.0`:

```diff
--- a/src/directx_renderer.rs
+++ b/src/directx_renderer.rs
@@ -1082,7 +1082,9 @@
 impl DirectComposition {
     pub fn new(dxgi_device: &IDXGIDevice, hwnd: HWND) -> Result<Self> {
         let comp_device = get_comp_device(dxgi_device)?;
-        let comp_target = unsafe { comp_device.CreateTargetForHwnd(hwnd, false) }?;
+        // Iris modification: keep the lower target free for native media.
+        // This orders the two visual trees inside one HWND, not on the desktop.
+        let comp_target = unsafe { comp_device.CreateTargetForHwnd(hwnd, true) }?;
         let comp_visual = unsafe { comp_device.CreateVisual() }?;
 
         Ok(Self {
```

All other files (`Cargo.toml`, `build.rs`, `src/gpui_renderer_d3d11.rs`, `src/directx_atlas.rs`, `src/directx_devices.rs`, `src/shaders.hlsl`, `LICENSE-APACHE`, `NOTICE`) are unmodified from upstream `gpui_renderer_d3d11 0.3.0`.

## Why This Patch Is Required

DirectComposition allows at most two composition targets per `HWND`: one lower target (`topmost = false`) and one upper target (`topmost = true`). The `topmost` flag orders those two visual trees *within* the single window and does **not** make the HWND desktop-topmost (`HWND_TOPMOST`).

Iris composes Windows video and native photos on the same `HWND` as GPUI's transparent chrome (`crates/iris/src/video/windows.rs`, which binds the lower target with `CreateTargetForHwnd(top_hwnd, false)`). Upstream `gpui_renderer_d3d11 0.3.0` hardcodes `topmost = false`, which collides with Iris's media target and prevents GPUI controls/overlays from compositing above the native D3D11/DirectComposition media surface. Switching GPUI's target to `topmost = true` eliminates the need for a separate `WS_POPUP` underlay window, desktop-switch polling, and Win32 Z-order tracking.

## Sync Rule & Upstream Exit Condition

- **Version sync:** Whenever workspace `gpui` / `gpui_platform_windows` is upgraded past `0.3.0`, this directory MUST be refreshed from the matching upstream `gpui_renderer_d3d11` crate version before re-applying the 1-line diff (do not let `third_party/gpui_renderer_d3d11/Cargo.toml` drift from the pinned `gpui` version).
- **Exit condition:** Delete `third_party/gpui_renderer_d3d11/` and remove `[patch.crates-io]` from root `Cargo.toml` as soon as upstream `gpui` / `gpui_renderer_d3d11` exposes a supported option to create its DirectComposition target with `topmost = true` (or accepts a caller-provided target/visual hook for underlaid media surfaces).
