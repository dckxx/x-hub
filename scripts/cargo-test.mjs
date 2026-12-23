#!/usr/bin/env node
/**
 * 跨平台 `cargo test` 入口（对应 package.json 的 `npm run tauri:test`）。
 *
 * 为什么需要一层包装：
 *  - Windows 上 tauri/wry 导入的 comctl32!TaskDialogIndirect 只存在于 Common-Controls v6，
 *    而 cargo 的测试 exe 不带清单 → 进程一启动就 STATUS_ENTRYPOINT_NOT_FOUND。
 *    所以 Windows 走 `scripts/cargo-test.ps1`（先构建、给每个测试 exe 嵌入 manifest、再直接跑）。
 *  - macOS / Linux 没有这个问题，直接 `cargo test` 即可。
 *
 * 额外参数原样透传给 cargo test（例如 `npm run tauri:test -- --lib`）；
 * 要给测试 exe 的参数写在 `--` 之后（例如 `npm run tauri:test -- --lib -- --nocapture`），
 * Windows 的 ps1 会按 `--` 拆开分别传给 cargo 与测试 exe。
 */
import { spawnSync } from 'node:child_process'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

const root = join(dirname(fileURLToPath(import.meta.url)), '..')
const manifest = join(root, 'src-tauri', 'Cargo.toml')
const extra = process.argv.slice(2)

function run(cmd, args) {
  const r = spawnSync(cmd, args, { stdio: 'inherit', cwd: root })
  if (r.error) {
    console.error(`[cargo-test] 无法执行 ${cmd}: ${r.error.message}`)
    process.exit(1)
  }
  return r.status ?? 1
}

/** PowerShell 单引号字面量转义（参数里的 `'` 双写） */
function psQuote(s) {
  return `'${String(s).replace(/'/g, "''")}'`
}

if (process.platform === 'win32') {
  // pwsh 优先；没装 PowerShell 7 时退回 Windows PowerShell
  const ps = spawnSync('pwsh', ['-NoProfile', '-Command', 'exit 0'], { stdio: 'ignore' })
  const shell = ps.status === 0 ? 'pwsh' : 'powershell'
  const script = join(root, 'scripts', 'cargo-test.ps1')
  const common = ['-NoProfile', '-ExecutionPolicy', 'Bypass']
  if (extra.length <= 1) {
    // 0/1 个参数：`-File ... -TestArgs <arg>` 能正确绑定到 string[]
    process.exit(
      run(shell, [
        ...common,
        '-File',
        script,
        ...(extra.length ? ['-TestArgs', extra[0]] : []),
      ]),
    )
  }
  // 多个参数：`pwsh -File` 对 [string[]] 参数只绑定第一个值（其余被丢掉），
  // 改用 -Command 以数组形式显式传给同一个 ps1。
  const call = `& ${psQuote(script)} -TestArgs @(${extra.map(psQuote).join(', ')}); exit $LASTEXITCODE`
  process.exit(run(shell, [...common, '-Command', call]))
}

// macOS / Linux：直接用 cargo（CARGO_HOME 若在项目内，调用方自行 export）
process.exit(run('cargo', ['test', '--manifest-path', manifest, ...extra]))
