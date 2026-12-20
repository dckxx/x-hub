# tao 0.38.0（x-hub 本地补丁）

来源：crates.io `tao 0.38.0`，仅打上 [tao #1470](https://github.com/tauri-apps/tao/issues/1470) 的修复
（[PR #1472](https://github.com/tauri-apps/tao/pull/1472)，尚未合并发布）。

## 为什么打补丁

0.38.0 的 `handle_os_dragging` 用 `WindowState::dragging` 防重入，而该标志只在
`WM_EXITSIZEMOVE` 里复位。快速单击标题栏时 `startDragging()` 经 JS → IPC 到达主线程时
左键已经抬起，Windows 不会进入模态移动循环，`WM_EXITSIZEMOVE` 不会到来——`dragging`
永远为 `true`，之后标题栏怎么拖都不动；在最大化窗口上调用 `startResizeDragging` 同理。
拖一次窗口边框触发 resize 循环（发 `WM_EXITSIZEMOVE`）后又能拖，是同一根因的反证。

## 改动

- `src/platform_impl/windows/event_loop.rs`：`WM_NCLBUTTONDOWN` 分支自己调用
  `DefWindowProcW` 并设置 `result`，返回后（移动循环结束，或根本没开始）把
  `dragging` 清零；不持有 `window_state` 锁调用（模态循环会重入窗口过程）。
- `src/platform_impl/windows/window.rs`：`PostMessageW` 失败时也清零 `dragging`；
  同时把 `WM_NCLBUTTONDOWN` 的 `lParam` 从「栈上 `POINTS` 的地址」改成打包的屏幕坐标
  （原写法异步投递后地址已失效，多屏负坐标也会错位）。

## 何时删除

等 `tao` 新版本包含 #1472 后：把 `src-tauri/Cargo.toml` 的 `[patch.crates-io]` 段删除，
再删掉整个 `src-tauri/vendor/tao`。
