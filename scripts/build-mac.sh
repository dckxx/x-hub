#!/usr/bin/env bash
# =============================================================================
# x-hub macOS 构建脚本
#
# 依赖（一次性）：
#   - Node.js 24+          https://nodejs.org  （Vite 8 要求 ^20.19 或 >=22.12，CI 用 24）
#   - Rust 1.92+          https://rustup.rs  （Cargo.toml rust-version = 1.92）
#   - Xcode Command Line Tools  （xcode-select --install）
#
# 用法：
#   ./scripts/build-mac.sh            # 构建 .app + .dmg（默认）
#   ./scripts/build-mac.sh --dev      # 以开发窗口模式运行（tauri dev）
#   ./scripts/build-mac.sh --test     # 运行 Rust 单元测试（cargo test，无需 GUI）
# =============================================================================
set -euo pipefail
cd "$(dirname "$0")/.."

MODE="${1:-build}"

require() {
  local cmd="$1"
  if ! command -v "$cmd" >/dev/null 2>&1; then
    echo "[✗] 缺少 $cmd"
    return 1
  fi
  echo "[✓] $cmd 已安装"
}

echo "==> 检查环境依赖 =="
missing=0
require node || missing=1
require npm || missing=1
require rustc || missing=1
require cargo || missing=1
if ! xcode-select -p >/dev/null 2>&1; then
  echo "[✗] 缺少 Xcode Command Line Tools（请运行：xcode-select --install）"
  missing=1
else
  echo "[✓] Xcode Command Line Tools 已安装"
fi
if [ "$missing" -ne 0 ]; then
  echo ""
  echo "请先安装缺失依赖后再运行本脚本。"
  exit 1
fi

echo ""
echo "==> 安装前端依赖 =="
npm install

case "$MODE" in
  dev|--dev)
    echo "==> 启动开发窗口（tauri dev）=="
    npm run tauri:dev
    ;;
  test|--test)
    echo "==> 运行 Rust 单元测试 =="
    (cd src-tauri && cargo test)
    ;;
  *)
    echo "==> 构建 macOS 安装包（.app + .dmg）=="
    npm run tauri:build
    # issue #61：无签名/坏密封的 arm64 .app 会被 macOS 判「已损坏」。tauri.conf.json
    # 已固定 ad-hoc signingIdentity "-"；本机构建也立即复验，不通过就别拿去分发。
    APP="src-tauri/target/release/bundle/macos/x-hub.app"
    if [ -d "$APP" ]; then
      codesign --verify --deep --strict --verbose=2 "$APP"
      echo "[✓] ad-hoc 签名密封校验通过"
    fi
    # 版本号从 package.json 动态读取（跟随上游同步，勿在此写死）
    VER=$(node -p "require('./package.json').version")
    echo ""
    echo "==> 完成（v$VER）。产物位于：src-tauri/target/release/bundle/"
    echo "     .app：src-tauri/target/release/bundle/macos/x-hub.app"
    echo "     .dmg：src-tauri/target/release/bundle/dmg/（文件名含构建架构，如 x-hub_${VER}_aarch64.dmg）"
    ;;
esac