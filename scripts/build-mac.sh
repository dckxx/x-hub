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
#   ./scripts/build-mac.sh                     # 本机构建 .app + .dmg（默认）
#   ./scripts/build-mac.sh --arch arm64        # 交叉编译 Apple Silicon
#   ./scripts/build-mac.sh --arch x64          # 交叉编译 Intel
#   ./scripts/build-mac.sh --debug             # debug 产物（便于排错）
#   ./scripts/build-mac.sh --dev               # 以开发窗口模式运行（tauri dev）
#   ./scripts/build-mac.sh --test              # 运行 Rust 单元测试（cargo test，无需 GUI）
# =============================================================================
set -euo pipefail
cd "$(dirname "$0")/.."

ARCH="native"
MODE="build"
PROFILE_ARGS=()

while [[ $# -gt 0 ]]; do
  case "$1" in
    dev|--dev) MODE="dev"; shift ;;
    test|--test) MODE="test"; shift ;;
    build|--build) shift ;;   # 显式写 build 也认（旧用法兼容）
    --arch) ARCH="${2:?--arch 需要 native / arm64 / x64}"; shift 2 ;;
    --arch=*) ARCH="${1#*=}"; shift ;;
    --debug) PROFILE_ARGS+=(--debug); shift ;;
    -h|--help) sed -n '2,17p' "$0"; exit 0 ;;
    *) echo "未知参数: $1" >&2; exit 1 ;;
  esac
done

# 参数合法性校验放在装依赖之前（非法参数不该先跑一遍 npm install）
case "$ARCH" in
  native|arm64|x64) ;;
  *) echo "--arch 只能是 native / arm64 / x64" >&2; exit 1 ;;
esac
if [[ "$MODE" != "build" && ( "$ARCH" != "native" || ${#PROFILE_ARGS[@]} -gt 0 ) ]]; then
  echo "--arch / --debug 仅用于构建模式（--$MODE 不接受它们）" >&2
  exit 1
fi

if [[ "$(uname -s)" != "Darwin" ]]; then
  echo "本脚本只能在 macOS 上运行（当前: $(uname -s)）" >&2
  exit 1
fi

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
  dev)
    if [[ "$ARCH" != "native" || ${#PROFILE_ARGS[@]} -gt 0 ]]; then
      echo "--arch / --debug 仅用于构建模式（--dev 直接由 tauri dev 决定产物形态）" >&2
      exit 1
    fi
    echo "==> 启动开发窗口（tauri dev）=="
    npm run tauri:dev
    ;;
  test)
    if [[ "$ARCH" != "native" || ${#PROFILE_ARGS[@]} -gt 0 ]]; then
      echo "--arch / --debug 仅用于构建模式（--test 直接跑 cargo test）" >&2
      exit 1
    fi
    echo "==> 运行 Rust 单元测试 =="
    (cd src-tauri && cargo test)
    ;;
  *)
    TARGET_ARGS=()
    case "$ARCH" in
      native) ;;
      arm64)
        rustup target add aarch64-apple-darwin >/dev/null
        TARGET_ARGS+=(--target aarch64-apple-darwin)
        ;;
      x64)
        rustup target add x86_64-apple-darwin >/dev/null
        TARGET_ARGS+=(--target x86_64-apple-darwin)
        ;;
      *) echo "--arch 只能是 native / arm64 / x64" >&2; exit 1 ;;
    esac

    echo "==> 构建 macOS 安装包（.app + .dmg，${ARCH}）=="
    # bash 3.2（macOS 自带）在 set -u 下展开空数组会报 unbound variable，用 +
    # 的写法兼容空数组。
    npm run tauri:build -- ${TARGET_ARGS[@]+"${TARGET_ARGS[@]}"} ${PROFILE_ARGS[@]+"${PROFILE_ARGS[@]}"} --bundles app,dmg

    # 产物目录：带 --target 时落在 target/<triple>/<profile>/bundle，否则 target/<profile>/bundle
    TRIPLE=""
    if [[ ${#TARGET_ARGS[@]} -gt 0 ]]; then
      TRIPLE="${TARGET_ARGS[1]}"
    fi
    PROFILE="release"
    if [[ ${#PROFILE_ARGS[@]} -gt 0 ]]; then
      PROFILE="debug"
    fi
    if [[ -n "$TRIPLE" ]]; then
      BUNDLE="src-tauri/target/${TRIPLE}/${PROFILE}/bundle"
    else
      BUNDLE="src-tauri/target/${PROFILE}/bundle"
    fi

    APP="$BUNDLE/macos/x-hub.app"
    if [ -d "$APP" ]; then
      # issue #61：无签名/坏密封的 arm64 .app 会被 macOS 判「已损坏」。tauri.conf.json
      # 已固定 ad-hoc signingIdentity "-"；本机构建也立即复验，不通过就别拿去分发。
      codesign --verify --deep --strict --verbose=2 "$APP"
      echo "[✓] ad-hoc 签名密封校验通过"

      # 架构核对：交叉编译/--debug 时产物位置与架构都容易与预期不符，用 lipo 确认
      echo "==> 核对产物架构"
      BIN="$APP/Contents/MacOS/x-hub"
      if [ -f "$BIN" ]; then
        ARCH_INFO=$(lipo -info "$BIN" 2>&1 || true)
        echo "  $ARCH_INFO"
        case "$ARCH" in
          arm64) EXPECT="arm64" ;;
          x64) EXPECT="x86_64" ;;
          native)
            if [ "$(uname -m)" = "arm64" ]; then EXPECT="arm64"; else EXPECT="x86_64"; fi
            ;;
          *) EXPECT="" ;;
        esac
        if [ -n "$EXPECT" ] && [[ "$ARCH_INFO" != *"$EXPECT"* ]]; then
          echo "[✗] 产物架构与预期（${EXPECT}）不符：${ARCH_INFO}" >&2
          exit 1
        fi
      else
        echo "[!] 未找到主二进制：$BIN" >&2
      fi
    else
      echo "[✗] 未找到产物：$APP" >&2
      exit 1
    fi

    # 版本号从 package.json 动态读取（跟随上游同步，勿在此写死）
    VER=$(node -p "require('./package.json').version")
    echo ""
    echo "==> 完成（v$VER）。产物位于：$BUNDLE"
    echo "     .app：$APP"
    echo "     .dmg：$BUNDLE/dmg/（文件名含构建架构，如 x-hub_${VER}_aarch64.dmg）"
    ;;
esac

cat <<'NOTE'

提示：
  - 已配置 ad-hoc 签名（signingIdentity: "-"），没有 Apple Developer ID、也未经公证；
    首次打开仍可能提示「未识别开发者」→ 到 系统设置 → 隐私与安全性 →「仍要打开」即可。
    若提示「已损坏，无法打开」那是签名密封被破坏（前面 codesign 复验不通过会先拦下）。
  - 数据默认在 ~/Library/Application Support/x-hub；便携模式把 portable 空文件放在
    .app 同级目录（数据写到同级 data/）。
  - 系统权限入口：设置 → 常规 → 系统权限（截图/录屏需「屏幕录制」，剪贴板自动粘贴需「辅助功能」）。
NOTE
