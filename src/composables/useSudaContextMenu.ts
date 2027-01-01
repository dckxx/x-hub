import { inject, ref } from 'vue'
import { isTauri, tauriApi, type InstalledBrowser, type Resource } from '../api/tauri'
import { useStore } from '../stores/workbench'
import { IS_MAC } from '../utils/platform'
import { isHttpWebTarget } from '../utils/web'
import { isTargetMissingError } from '../utils/launchError'
import type { ContextMenuItem } from '../components/ContextMenu.vue'

/** 右键菜单单实例状态：<ContextMenu> 的 visible / x / y / items 原样透传 */
export interface SudaMenuState {
  visible: boolean
  x: number
  y: number
  items: ContextMenuItem[]
}

type ToastFn = (msg: string, action?: { label: string; onClick: () => void }) => void

/**
 * 本机已安装浏览器列表（Rust 枚举注册表 StartMenuInternet）：模块级缓存，速达页与工作台卡片共用。
 * 列表在应用运行期几乎不变，枚举一次即可；挂载时 warmupBrowsers 预热，右键「用 XX 打开」即开即用
 */
let browserCache: InstalledBrowser[] | null = null

async function installedBrowsers(): Promise<InstalledBrowser[]> {
  if (browserCache === null) {
    try {
      browserCache = isTauri() ? await tauriApi.listInstalledBrowsers() : []
    } catch {
      browserCache = []
    }
  }
  return browserCache
}

/**
 * 速达「资源」右键菜单的唯一实现（2026-12-30 自 Suda.vue 抽出，工作台「自定义速达」卡片
 * SudaCustomCard 同款右键）：菜单项构造（打开 / 以管理员身份运行 / 打开文件所在位置 /
 * 网页多开方式 / 移动到分区二级 / 编辑 / 删除）与全部动作都在这里，调用方只负责
 * 挂 <ContextMenu>、把 menu 状态透传出去，以及通过 onEdit 打开各自的资源表单弹窗。
 *
 * 卡片点击启动、行内删除也用这里返回的 openResource / deleteResource，保证
 * 「应用已卸载时给删除出口」「删除可撤销」两条口径在速达页与工作台卡片之间一致。
 */
export function useSudaContextMenu(options: { onEdit: (r: Resource) => void }) {
  const store = useStore()
  const showToast = inject<ToastFn>('showToast', () => {})

  const menu = ref<SudaMenuState>({ visible: false, x: 0, y: 0, items: [] })

  function openMenu(e: { clientX: number; clientY: number }, items: ContextMenuItem[]) {
    // 必须延迟到当前事件派发结束后再置位：ContextMenu 在 window 上监听 contextmenu/click
    // 用于点击别处关闭菜单，若在同一事件派发内同步置位，紧跟的全局关闭监听会在
    // props 更新后立即把菜单关掉（表现为右键无反应）；已开时右键另一资源也无法重定位
    setTimeout(() => {
      menu.value = { visible: true, x: e.clientX, y: e.clientY, items }
    }, 0)
  }

  /** 预热浏览器列表：右键「用 XX 打开」不用等注册表枚举完才弹出 */
  function warmupBrowsers() {
    void installedBrowsers()
  }

  async function openResource(r: Resource) {
    try {
      await store.launchResource(r.id)
    } catch (e) {
      // 应用已卸载/移动：给一条能直接清理的出口，而不是只留一句看不清的路径报错
      if (isTargetMissingError(e)) {
        showToast(`找不到「${r.name}」对应的应用（可能已卸载或移动），可以删除这个条目`, {
          label: '删除',
          onClick: () => void deleteResource(r),
        })
        return
      }
      showToast(`无法打开「${r.name}」：${String(e)}`)
    }
  }

  async function deleteResource(r: Resource) {
    await store.removeResource(r.id)
    showToast(`已删除「${r.name}」`, {
      label: '撤销',
      onClick: async () => {
        await store.addResource({
          kind: r.kind,
          name: r.name,
          target: r.target,
          category: r.category,
          icon: r.icon,
          args: r.args,
          // 所属分区可能已被删除：按现存分区兜底，避免恢复时因分区不存在而失败
          zoneId: store.state.zones.some((z) => z.id === r.zone_id) ? r.zone_id : null,
          description: r.description,
          remarkLabel: r.remark_label,
          isCommand: r.is_command,
          allowMulti: r.allow_multi,
        })
        showToast('已恢复')
      },
    })
  }

  /** 以管理员身份运行（UAC 确认）：仅「程序」资源有提权语义 */
  async function openAsAdmin(r: Resource) {
    try {
      await store.launchResourceAsAdmin(r.id)
    } catch (e) {
      showToast(`无法以管理员身份运行「${r.name}」：${String(e)}`)
    }
  }

  /** 在资源管理器中打开该资源所在位置并选中它 */
  async function revealInExplorer(r: Resource) {
    try {
      await store.revealResourceInExplorer(r.id)
    } catch (e) {
      showToast(`无法打开「${r.name}」所在位置：${String(e)}`)
    }
  }

  async function openInWindow(r: Resource) {
    try {
      await store.openResourceInWindow(r.id)
    } catch (e) {
      showToast(String(e))
    }
  }

  async function openWithBrowser(r: Resource, b: InstalledBrowser) {
    try {
      await store.openResourceInBrowser(r.id, b.exe)
    } catch (e) {
      showToast(`无法用「${b.name}」打开：${String(e)}`)
    }
  }

  // ---- 右键「移动到分区」：点开二级列表（分区 + 未分区；当前归属不出现） ----
  function moveResourceToZone(r: Resource, zoneId: number | null) {
    if (r.zone_id === zoneId) return
    void store
      .setResourcesZone([r.id], zoneId)
      .then(() => {
        const name = store.state.zones.find((z) => z.id === zoneId)?.name
        showToast(zoneId == null ? '已移入未分区' : `已移入「${name}」`)
      })
      .catch((e) => showToast(String(e)))
  }

  /** 二级菜单沿用原右键坐标（ContextMenu 单实例换内容，视觉等同子菜单展开） */
  function openZoneMoveMenu(anchor: { clientX: number; clientY: number }, r: Resource) {
    const items: ContextMenuItem[] = store.state.zones
      .filter((z) => z.id !== r.zone_id)
      .map((z) => ({ label: `移入「${z.name}」`, onClick: () => moveResourceToZone(r, z.id) }))
    if (r.zone_id != null) {
      items.push({ label: '移入「未分区」', onClick: () => moveResourceToZone(r, null) })
    }
    if (!items.length) return
    openMenu({ clientX: anchor.clientX, clientY: anchor.clientY }, items)
  }

  /** 资源右键菜单入口（contextmenu 事件）：阻止原生菜单、按资源类型构造菜单项并打开 */
  async function openResourceMenu(e: MouseEvent, r: Resource) {
    e.preventDefault()
    const items: ContextMenuItem[] = [{ label: '打开', onClick: () => void openResource(r) }]
    const isApp = r.kind === 'app'
    // UAC 提权是 Windows 专属（PowerShell Start-Process -Verb RunAs）；macOS 无对应语义，不显示。
    // 命令模式（issue #57）不走「程序 + shell 参数」的提权链路，不显示。
    if (isApp && !r.is_command && !IS_MAC) {
      items.push({ label: '以管理员身份运行', onClick: () => void openAsAdmin(r) })
    }
    // 「打开文件所在位置」只对本地路径型资源有意义（程序/文件），网页与命令没有所在目录
    if (r.kind !== 'web' && !r.is_command) {
      // 平台用语：Windows 是资源管理器的「打开文件所在位置」，macOS 是访达的「在访达中显示」
      items.push({ label: IS_MAC ? '在访达中显示' : '打开文件所在位置', onClick: () => void revealInExplorer(r) })
    }
    // smb/ftp 等远程协议只有系统能打开：内嵌面板/独立窗口/指定浏览器入口只对 http(s) 出
    let isWeb = false
    if (r.kind === 'web') {
      isWeb = true
      if (isHttpWebTarget(r.target)) {
        // 显式覆盖默认打开方式（默认方式见 设置 → 功能 → 速达）
        items.push({ label: '在内嵌面板打开', dividerBefore: true, onClick: () => store.openWebPanel(r.id) })
        items.push({ label: '在独立窗口打开', onClick: () => void openInWindow(r) })
        const browsers = await installedBrowsers()
        for (const b of browsers) {
          items.push({ label: `用 ${b.name} 打开`, onClick: () => void openWithBrowser(r, b) })
        }
      }
    }
    // 移动到分区：只在建了分区后出现（当前归属不进列表；点开二级菜单沿用本坐标）
    if (store.state.zones.length > 0) {
      items.push({
        label: '移动到分区',
        dividerBefore: isWeb,
        onClick: () => openZoneMoveMenu(e, r),
      })
    }
    items.push({
      label: '编辑',
      dividerBefore: isWeb && store.state.zones.length === 0,
      onClick: () => options.onEdit(r),
    })
    items.push({
      label: '删除',
      danger: true,
      onClick: () => void deleteResource(r),
    })
    openMenu(e, items)
  }

  return { menu, openMenu, openResourceMenu, openResource, deleteResource, warmupBrowsers }
}
