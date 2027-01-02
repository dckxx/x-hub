<script setup lang="ts">
import { computed, defineAsyncComponent, nextTick, onBeforeUnmount, onMounted, onUnmounted, provide, ref, watch } from 'vue'
import { listen } from '@tauri-apps/api/event'
import TitleBar from '../components/TitleBar.vue'
import SudaWebPanel from '../components/SudaWebPanel.vue'
import TodoCard from '../components/TodoCard.vue'
import TodoCalendarCard from '../components/TodoCalendarCard.vue'
import Suda from '../components/Suda.vue'
import NotesOverviewCard from '../components/NotesOverviewCard.vue'
import DiaryCard from '../components/DiaryCard.vue'
import TodoOverviewCard from '../components/TodoOverviewCard.vue'
import ResourcesOverviewCard from '../components/ResourcesOverviewCard.vue'
import SudaCustomCard from '../components/SudaCustomCard.vue'
import SysMonitorCard from '../components/SysMonitorCard.vue'
import PromptBoxCard from '../components/PromptBoxCard.vue'
import RecentBar from '../components/RecentBar.vue'
import ClockCard from '../components/ClockCard.vue'
import WeatherCard from '../components/WeatherCard.vue'
import StickyCard from '../components/StickyCard.vue'
import CountdownCard from '../components/CountdownCard.vue'
import ContextMenu, { type ContextMenuItem } from '../components/ContextMenu.vue'
import { useStore } from '../stores/workbench'
import { isTauri, tauriApi } from '../api/tauri'
import { effectiveKeepAliveIds } from '../utils/extensionKeepAlive'
import { useTitlebarWidget } from '../composables/useTitlebarWidget'
import { appLock } from '../composables/useAppLock'
import { convertFileSrc } from '@tauri-apps/api/core'
import type { Countdown, ExtShortcutFired, ExtensionEntry, KbScope, Note, RecorderResult, Resource, Todo } from '../api/tauri'
import { playChime } from '../utils/chime'
import { hasFloatingSurface } from '../utils/floatingSurface'
import { isTargetMissingError } from '../utils/launchError'
import { FileText, FolderOpen, LayoutDashboard, Library, ListTodo, MessageSquare, MoreHorizontal, Puzzle, Settings, ChevronLeft, ChevronRight } from '@lucide/vue'
import type { Component } from 'vue'
import { useTheme } from '../composables/useTheme'
import {
  broadcastThemeToFrames,
  hasLiveExtensionFrame,
  queueExtensionEvent,
  sendEventToExtension,
} from '../composables/themeTokens'
import { iconSrc } from '../composables/useResourceIcon'
import {
  dashPlacementHideTitle,
  dashPlacementTitle,
  dashVariantDef,
  useDashboardLayout,
  type DashPlacement,
} from '../composables/useDashboardLayout'
import SettingsSkeleton from '../components/SettingsSkeleton.vue'
// AI 助手视图的左侧会话列表（轻组件，与常驻 ChatPanel 并排渲染，见约定 33）
import ChatSessionSidebar from '../components/ChatSessionSidebar.vue'
import type ChatPanelComponent from '../components/ChatPanel.vue'

// 大体量/低频视图异步分包按需加载，缩小首屏主 chunk
// 速记视图：两栏容器（NoteFolderTree 树 + NoteEditor，编辑器在其内部异步分包）
const SpeednoteView = defineAsyncComponent(() => import('../components/SpeednoteView.vue'))
// 知识库视图：资料库 / 文档详情 / 添加资料 / 检索测试（按需分包）
const KnowledgeBaseView = defineAsyncComponent(() => import('../components/kb/KnowledgeBaseView.vue'))
const GlobalSearch = defineAsyncComponent(() => import('../components/GlobalSearch.vue'))
// 待办视图：自带编辑弹层 / 确认弹窗 / 日期时间字段，体量大且非首屏，同样按需分包
const TodoView = defineAsyncComponent(() => import('../components/TodoView.vue'))
// 设置页：加载期间用同骨架占位（**delay 0**：以前设 80ms 是为了避免骨架一闪而过，
// 结果那 80ms 是纯空白 —— 用户感知到的「点设置先空白」有一半来自这里）
// 另外启动后空闲时预热这个 chunk，点「设置」时直接命中模块缓存，几乎零等待。
const SettingsView = defineAsyncComponent({
  loader: () => import('../components/SettingsView.vue'),
  loadingComponent: SettingsSkeleton,
  delay: 0,
})
const PromptManageDialog = defineAsyncComponent(() => import('../components/PromptManageDialog.vue'))
const SudaCustomEditDialog = defineAsyncComponent(() => import('../components/SudaCustomEditDialog.vue'))
const ChatPanel = defineAsyncComponent(() => import('../components/ChatPanel.vue'))
const ExtensionCenter = defineAsyncComponent(() => import('../components/ExtensionCenter.vue'))
const ExtensionView = defineAsyncComponent(() => import('../components/ExtensionView.vue'))
const DashboardLayoutEditor = defineAsyncComponent(() => import('../components/DashboardLayoutEditor.vue'))

const store = useStore()

// 初始化三轴主题系统（应用 data-theme/data-preset/inline --accent，监听系统变化）
useTheme()

// ---- 应用壁纸：主窗口所有视图共用，浮窗不跟随；文件失效时静默回退渐变背景 ----
// 壁纸单一套，所有主题模式共用同一张
const wallpaperFailed = ref(false)
watch(
  () => store.state.config.wallpaper_path,
  () => {
    wallpaperFailed.value = false
  },
)
const wallpaperSrc = computed(() => {
  const p = store.state.config.wallpaper_path
  if (!p || wallpaperFailed.value || !isTauri()) return ''
  return convertFileSrc(p)
})

// 蒙版不透明度钳制 0–0.85：85% 封顶保证壁纸仍可辨识
const wallpaperVeil = computed(() =>
  Math.min(0.85, Math.max(0, store.state.config.wallpaper_veil)),
)

// 壁纸在场标记（html data-wallpaper）：壁纸态可读性增强的作用域开关。
// data-wallpaper-clear：卡片真实透底（低玻璃透明度或沉浸模式）时才为真，控制卡片文字光晕的启停
watch(
  [
    wallpaperSrc,
    () => store.state.config.glass_opacity,
    () => store.state.config.wallpaper_immersive,
  ] as const,
  ([src, glass, immersive]) => {
    const el = document.documentElement
    if (src) {
      el.dataset.wallpaper = '1'
    } else {
      delete el.dataset.wallpaper
    }
    if (src && (immersive || glass < 0.9)) {
      el.dataset.wallpaperClear = '1'
    } else {
      delete el.dataset.wallpaperClear
    }
    // 壁纸态切换会翻转扩展令牌（压墨/白墨），重新广播给扩展 iframe
    requestAnimationFrame(() => broadcastThemeToFrames())
  },
  { immediate: true },
)

function onWallpaperError() {
  wallpaperFailed.value = true
}

// ---- 视图切换（统一导航范式：每个侧栏项 = 一个独立视图） ----
const navigation = [
  { id: 'dashboard', label: '工作台', icon: LayoutDashboard },
  { id: 'todos', label: '待办', icon: ListTodo },
  { id: 'notes', label: '速记', icon: FileText },
  { id: 'kb', label: '知识库', icon: Library },
  { id: 'suda', label: '速达', icon: FolderOpen },
  { id: 'chat', label: 'AI 助手', icon: MessageSquare },
] as const

// 「AI 助手」= 完整侧栏视图（左会话列表 + 右会话框，AI 对话第三形态，见约定 33）
const visibleNavigation = navigation

// 设置不在顶部导航列表，作为独立入口固定在侧栏左下角，但同样是视图切换逻辑
// 自定义布局编辑器也是独立视图（从设置进入，完成后回主页面）
type ViewId =
  | (typeof navigation)[number]['id']
  | 'settings'
  | 'layout-editor'
  | 'extensions'
  | 'extension'
  | 'suda-web'
const activeView = ref<ViewId>('dashboard')

// 「AI 助手」入口：切到完整视图并收起抽屉——主窗同一时刻只挂一个 ChatPanel 实例，
// 双实例会对同一会话各挂一份流式/事件监听（约定 33）
function onNavClick(id: ViewId) {
  if (id === 'chat') {
    enterChatView()
    return
  }
  // 用户主动从侧栏进入知识库 = 看资料库首页（不重放上一次引用跳转）
  if (id === 'kb') {
    kbOpenRequest.value = null
    if (activeView.value === 'kb') kbViewRef.value?.goBackToLibrary()
  }
  activeView.value = id
}

// 进入「AI 助手」视图的唯一入口：先收抽屉再切视图。侧栏点击、悬浮球 view:chat
// 都必须走这里。ChatPanel 是常驻单实例（约定 33），视图形态只是同一个实例换容器
// 布局；这里收抽屉是为了离开视图后抽屉不突然弹回（保持「进视图收抽屉」的既有手感）
function enterChatView() {
  chatPanelAlive.value = true
  if (chatOpen.value) {
    chatOpen.value = false
    persistChatPanelSize()
  }
  activeView.value = 'chat'
}

// ---- 知识库 ↔ AI 助手 ----
// 知识库页只做资料管理与跳转；问答统一在 AI 助手（带 scope 的「知识库」开关）。
// 入口一：知识库页「用 AI 助手提问」/「问这份资料」→ 切 AI 助手并设置本次会话的 scope。
// 入口二：AI 回答里的引用 / 来源卡 → 切知识库并通过 openRequest（含 chunkId）定位高亮。
const kbOpenRequest = ref<{ documentId: number; chunkId?: number | null; nonce: number } | null>(null)
const kbViewRef = ref<{ goBackToLibrary: () => void } | null>(null)
let kbOpenNonce = 0

async function waitChatPanelReady(timeoutMs = 3000) {
  const deadline = Date.now() + timeoutMs
  while (Date.now() < deadline) {
    if (chatPanelRef.value) return chatPanelRef.value
    await new Promise((r) => setTimeout(r, 40))
  }
  return null
}

async function onKbAsk(scope: KbScope) {
  enterChatView()
  const panel = await waitChatPanelReady()
  if (!panel) return
  try {
    await panel.startKbAsk(scope)
  } catch (e) {
    // ChatPanel 内部会 toast；这里只避免未处理 rejection
    console.warn('开启知识库问答失败', e)
  }
}

function onKbCitation(payload: { documentId: number; chunkId: number }) {
  kbOpenRequest.value = { documentId: payload.documentId, chunkId: payload.chunkId, nonce: ++kbOpenNonce }
  activeView.value = 'kb'
}

// ---- 扩展打开：扩展中心点开某个扩展 → 主区渲染扩展入口（view 形态） ----
const openedExtension = ref<{ id: string; surface: string | null; name: string } | null>(null)
const drawerExtension = ref<{ id: string; surface: string | null; name: string } | null>(null)
// 强制重载计数：WebView2 在窗口后台久置后可能丢弃扩展 iframe 内容（恢复前台后空白），
// 而点击「同一个」已打开的扩展时 extId/surface 均不变、useExtensionFrame 的 watch 不触发，
// 表现为点了没反应——每次打开都递增，强制 iframe 重新导航
const extensionReloadTick = ref(0)
const installedExtensions = ref<ExtensionEntry[]>([])
/** 标题栏小部件默认显示位（manifest.titlebarOptions.position）：传给 TitleBar 作用户显式设置之前的回退 */
const titlebarDefaults = computed(() => {
  const map: Record<string, string> = {}
  for (const e of installedExtensions.value) {
    if (e.titlebar_position) map[e.id] = e.titlebar_position
  }
  return map
})

function onOpenExtension(ext: ExtensionEntry) {
  // 扩展中心点开扩展 = 按该扩展的「打开方式」打开（设置弹窗里配置，默认 view=软件内）。
  // view 保持旧的 surface:null（入口按 manifest 默认形态解析），window/drawer 走分流
  const mode = store.state.config.extension_open_modes?.[ext.id] ?? 'view'
  if (mode === 'view') {
    extensionReloadTick.value++
    openedExtension.value = { id: ext.id, surface: null, name: ext.name }
    activeView.value = 'extension'
    return
  }
  openExtensionSurface(ext.id, mode)
}

// ---- 速达「应用内打开网页」：主窗内嵌面板（ADR 0011） ----
// store.launchResource 在网页条目 + panel 模式时派发 CustomEvent（store 不持有视图状态），
// 这里切到 suda-web 视图渲染 SudaWebPanel（挂载时按内容区矩形调 suda_panel_show）
const sudaWebPanel = ref<{ id: number; url: string; name: string } | null>(null)
let viewBeforeSudaWeb: ViewId = 'suda'

function openSudaWebPanel(detail: { id: number; url: string; name: string }) {
  if (activeView.value !== 'suda-web') viewBeforeSudaWeb = activeView.value
  sudaWebPanel.value = detail
  activeView.value = 'suda-web'
}

function onSudaWebPanelEvent(e: Event) {
  const detail = (e as CustomEvent<{ id: number; url: string; name: string }>).detail
  if (detail && typeof detail.id === 'number') openSudaWebPanel(detail)
}

function closeSudaWebPanel() {
  void tauriApi.sudaPanelHide().catch(() => {})
  sudaWebPanel.value = null
  activeView.value = viewBeforeSudaWeb
}

// 经侧栏等途径离开面板视图时也要收起子 webview（面板没有侧栏入口，回不去即应隐藏）
watch(activeView, (now, prev) => {
  if (prev === 'suda-web' && now !== 'suda-web') {
    void tauriApi.sudaPanelHide().catch(() => {})
    sudaWebPanel.value = null
  }
})

// 锁屏时退出速达内嵌网页视图：面板是原生子 webview（独立 HWND），会盖在主 WebView
// 的锁屏层之上且仍可交互 → 必须卸载（SudaWebPanel onBeforeUnmount / view watcher 会销毁子 webview）
watch(
  () => appLock.locked,
  (locked) => {
    if (locked && activeView.value === 'suda-web') closeSudaWebPanel()
  },
)

async function refreshInstalledExtensions() {
  if (!isTauri()) return
  try {
    installedExtensions.value = await tauriApi.listExtensions()
    pruneStalePinnedExtensions()
  } catch {
    // 忽略：扩展列表加载失败时侧栏仅保留已缓存的条目
  }
}

// 卸载后同步清理配置里残留的固定 id（否则下次重启侧栏会出现失效条目，点击报“不存在”）
function pruneStalePinnedExtensions() {
  const pinned = store.state.config.sidebar_extensions ?? []
  const validIds = new Set(installedExtensions.value.map((e) => e.id))
  const stale = pinned.filter((id) => !validIds.has(id))
  if (stale.length > 0) {
    store.setSidebarExtensionBulk(pinned.filter((id) => validIds.has(id)))
  }
  // 常驻/随应用启动同口径：卸载后清配置残留（实例销毁由 keepAliveIds 剪枝 watch 收尾）
  const keepAlive = store.state.config.extension_keep_alive ?? []
  const autostart = store.state.config.extension_autostart ?? []
  const keepAliveValid = keepAlive.filter((id) => validIds.has(id))
  const autostartValid = autostart.filter((id) => validIds.has(id))
  if (keepAliveValid.length !== keepAlive.length || autostartValid.length !== autostart.length) {
    store.setExtensionKeepAliveBulk(keepAliveValid, autostartValid)
  }
  // 标题栏小部件位置映射同口径清理（残留键无害但会随卸载累积）
  const posMap = store.state.config.titlebar_widget_positions ?? {}
  const posEntries = Object.entries(posMap).filter(([id]) => validIds.has(id))
  if (posEntries.length !== Object.keys(posMap).length) {
    store.setTitlebarWidgetSlotsBulk(Object.fromEntries(posEntries))
  }
}

function onExtensionsChanged() {
  void refreshInstalledExtensions()
}

// 固定到左侧栏的扩展：点击侧栏菜单即在主区打开（view 形态）
const pinnedExtensionIds = computed(() => store.state.config.sidebar_extensions ?? [])

const sidebarExtensions = computed(() =>
  installedExtensions.value.filter(
    (e) =>
      pinnedExtensionIds.value.includes(e.id) &&
      !e.invalid &&
      !e.disabled &&
      (e.missing_dependencies ?? []).length === 0,
  ),
)

function openSidebarExtension(ext: ExtensionEntry) {
  // 按扩展设置的「默认打开方式」打开：view（主区）/ window（独立窗口）/ drawer（抽屉）
  const mode = store.state.config.extension_open_modes?.[ext.id] ?? 'view'
  openExtensionSurface(ext.id, mode)
}

// 进出扩展中心时刷新侧栏扩展列表（新装/卸载/固定后即时反映）
watch(activeView, (v) => {
  if (v === 'extensions') void refreshInstalledExtensions()
})

// ---- 扩展常驻（view 形态）----
// 常驻实例的 iframe 永居「停车场」层（iframe 在 DOM 中挪窝必重载，不能搬进搬出），
// 靠 v-show 切换显示：切走页面层隐藏、实例继续跑；只有关开关/卸载/禁用才销毁实例。
// 在跑清单放 store（keepAliveRunning，仅运行期）：侧栏绿点与扩展中心「常驻」标签同读一份，
// 反映实例真实在跑而非配置开关——「结束本次常驻」只销毁实例不动配置，绿点须随之熄灭
const keepAliveMounted = computed(() => store.state.keepAliveRunning)
const keepAliveReloadTicks = ref<Record<string, number>>({})
// 标题栏小部件：挂载监听 + 实例销毁/剪枝/重载时撤下（占位权随常驻实例走，见组合式函数）
const titlebar = useTitlebarWidget()
// 「随应用启动」错峰：主窗就绪后延迟再挂，避免启动期并发加载扩展页面抢 CPU/网络
const AUTOSTART_DELAY_MS = 8000
const AUTOSTART_STAGGER_MS = 600

// 生效常驻 = keep_alive ∪ autostart（「随应用启动」隐含常驻），且仍已安装、可用：
// 卸载/禁用/清单失效即出局（实例由下方剪枝 watch 销毁）
const keepAliveIds = computed(() => {
  const installed = new Map(installedExtensions.value.map((e) => [e.id, e]))
  return effectiveKeepAliveIds(store.state.config).filter((id) => {
    const e = installed.get(id)
    return !!e && !e.invalid && !e.disabled
  })
})

function isExtKeepAlive(extId: string): boolean {
  return keepAliveIds.value.includes(extId)
}

/** 把扩展挂进常驻停车场（幂等）：openExtensionSurface 分流与下方兜底 watch 共用 */
function ensureKeepAliveMounted(extId: string) {
  if (!store.state.keepAliveRunning.includes(extId)) {
    store.setKeepAliveRunning([...store.state.keepAliveRunning, extId])
  }
}

/** 结束本次常驻（临时语义）：销毁当前实例并回到扩展中心，配置不动——下次打开照旧常驻；
 *  彻底关闭常驻请走扩展详情弹窗或设置 → 扩展。绿点随实例销毁熄灭 */
function stopKeepAliveInstance(extId: string) {
  store.setKeepAliveRunning(store.state.keepAliveRunning.filter((id) => id !== extId))
  delete keepAliveReloadTicks.value[extId]
  titlebar.clearOf(extId)
  if (openedExtension.value?.id === extId) {
    openedExtension.value = null
    activeView.value = 'extensions'
  }
}

// ---- 侧栏固定扩展的右键菜单：常驻实例的宿主操作入口（刷新页面 / 重启后端 / 结束本次常驻）。
//      不放扩展视图右上角——那是扩展自己的按钮区，宿主按钮叠上去会误触 ----
const sidebarExtMenu = ref<{ x: number; y: number; extId: string } | null>(null)

const sidebarExtMenuItems = computed<ContextMenuItem[]>(() => {
  const id = sidebarExtMenu.value?.extId
  if (!id || !store.state.keepAliveRunning.includes(id)) return []
  const ext = installedExtensions.value.find((e) => e.id === id)
  const items: ContextMenuItem[] = [
    {
      // 「刷新页面」= 只重载扩展页面（iframe 重新导航），不动 Node 后端进程；
      // 「重启后端」= 停掉 service 进程再起——改了后端代码用这个（刷新拿不到新逻辑）
      label: '刷新页面',
      onClick: () => {
        // 旧页面即将销毁：先撤下它的小部件，扩展重新启动后自行再推（防死 iframe 僵尸占位）
        titlebar.clearOf(id)
        keepAliveReloadTicks.value[id] = (keepAliveReloadTicks.value[id] ?? 0) + 1
      },
    },
  ]
  if (ext?.runtime === 'service') {
    items.push({
      label: '重启后端',
      onClick: async () => {
        try {
          await tauriApi.restartExtensionService(id)
          showToast('后端已重启')
        } catch (e) {
          showToast(`重启后端失败：${String(e)}`)
        }
      },
    })
  }
  items.push({
    label: '关闭',
    danger: true,
    dividerBefore: true,
    onClick: () => stopKeepAliveInstance(id),
  })
  return items
})

function onSidebarExtContextMenu(ext: ExtensionEntry, e: MouseEvent) {
  // 实例没在跑时没有可操作项：不开菜单（左键打开、开关在详情弹窗）
  if (!store.state.keepAliveRunning.includes(ext.id)) return
  // ⚠️ 必须 stopPropagation：ContextMenu 的 globalClose 挂在 window 的 contextmenu 上，
  // 冒泡过去会在微任务里把刚打开的菜单当场关掉（菜单闪现即消失，合成事件测不出）
  e.stopPropagation()
  e.preventDefault()
  sidebarExtMenu.value = { x: e.clientX, y: e.clientY, extId: ext.id }
}

// 兜底：在详情弹窗里把「当前正开着」的扩展切成常驻时不经过 openExtensionSurface，
// 这里补挂载（watch 默认 flush pre，先于渲染执行，避免「层已切换、实例还没挂」的空白帧）
watch(() => [activeView.value, openedExtension.value?.id] as const, ([view, id]) => {
  if (view === 'extension' && id && isExtKeepAlive(id)) ensureKeepAliveMounted(id)
})

// 剪枝：关开关/卸载/禁用/清单失效后销毁对应实例——扩展都没了 iframe 还在跑，
// 既耗内存又违反「权限撤销后不得让隐藏 iframe 继续按旧 CSP 联网」的既定口径
watch([keepAliveIds, installedExtensions], () => {
  const valid = new Set(keepAliveIds.value)
  const running = store.state.keepAliveRunning
  const removed = running.filter((id) => !valid.has(id))
  if (!removed.length) return
  store.setKeepAliveRunning(running.filter((id) => valid.has(id)))
  // 实例随之销毁：标题栏小部件一并撤下（不撤会留下死 iframe 的僵尸占位）
  removed.forEach((id) => titlebar.clearOf(id))
  // 被移除的实例若正开着：扩展已卸载/禁用/失效时主区退回扩展中心（没有可显示的东西了）；
  // 只是关掉常驻开关的则什么都不做——isExtKeepAlive 已变 false，普通实例自然接管
  const openId = openedExtension.value?.id
  if (openId && removed.includes(openId)) {
    const stillUsable = installedExtensions.value.some((e) => e.id === openId && !e.invalid && !e.disabled)
    if (!stillUsable) {
      openedExtension.value = null
      activeView.value = 'extensions'
    }
  }
})

// 「随应用启动」：主窗就绪后错峰挂载。fire 时按当时配置现算——启动头几秒里改的配置也正确
function scheduleKeepAliveAutostart() {
  if (!isTauri()) return
  window.setTimeout(() => {
    effectiveKeepAliveIds({ extension_autostart: store.state.config.extension_autostart }).forEach(
      (id, i) => {
        window.setTimeout(() => {
          if (isExtKeepAlive(id)) ensureKeepAliveMounted(id)
        }, i * AUTOSTART_STAGGER_MS)
      },
    )
  }, AUTOSTART_DELAY_MS)
}

// 扩展 module 内通过 runtime.open(surface) 请求打开自身某个形态（通用能力）
const VALID_EXT_SURFACES = new Set(['view', 'window', 'drawer'])

function openExtensionSurface(extId: string, surface: string, opts?: { reuse?: boolean }) {
  const s = VALID_EXT_SURFACES.has(surface) ? surface : 'view'
  const ext = installedExtensions.value.find((e) => e.id === extId)
  if (s === 'window') {
    tauriApi.openExtensionWindow(extId).catch((e) => {
      showToast(`打开窗口失败：${String(e)}`)
    })
    return
  }
  // reuse（快捷键触发）：该形态的 iframe 已真正加载着就只切视图、不重载——
  // 常规路径每次都递增 extensionReloadTick 强制重载（约定 39 自愈），快捷键若也重载会丢扩展内未保存的状态
  if (opts?.reuse && hasLiveExtensionFrame(extId, s)) {
    if (s === 'drawer') {
      drawerExtension.value = { id: extId, surface: 'drawer', name: ext?.name ?? extId }
    } else {
      openedExtension.value = { id: extId, surface: s, name: ext?.name ?? extId }
      activeView.value = 'extension'
    }
    return
  }
  if (s === 'drawer') {
    extensionReloadTick.value++
    drawerExtension.value = { id: extId, surface: 'drawer', name: ext?.name ?? extId }
    return
  }
  // 常驻扩展的 view 走停车场实例：不递增 extensionReloadTick（切回绝不自动重载，保状态），
  // 本会话首次打开即挂载，之后切页不销毁
  if (isExtKeepAlive(extId)) {
    ensureKeepAliveMounted(extId)
    openedExtension.value = { id: extId, surface: s, name: ext?.name ?? extId }
    activeView.value = 'extension'
    return
  }
  extensionReloadTick.value++
  openedExtension.value = { id: extId, surface: s, name: ext?.name ?? extId }
  activeView.value = 'extension'
}

function closeExtension() {
  openedExtension.value = null
  activeView.value = 'extensions'
}

function closeExtensionDrawer() {
  drawerExtension.value = null
}

// ---- 侧边栏收起（展开功能默认关闭，侧栏默认收起；开启后显示展开/收起按钮） ----
const sidebarCollapsed = ref(true)

function toggleSidebar() {
  sidebarCollapsed.value = !sidebarCollapsed.value
}

// ---- 侧栏展开态宽度（设置 → 外观的滑块 / 侧栏右缘拖拽手柄，两条入口同一份口径）----
/** 宽度范围：下限 200（再窄导航文字就挤成竖排），上限 360（超过就吃掉内容区） */
const SIDEBAR_MIN_W = 200
const SIDEBAR_MAX_W = 360

/** 拖拽中的临时宽度：只在拖拽期间存在，松手落盘后清空回配置值。
 *  拖拽期不写配置（每像素都 saveConfig 会把配置写爆），松手才一次落盘 */
const sidebarWidthDraft = ref<number | null>(null)

/** 生效宽度：拖拽草稿优先，否则取配置（老配置缺字段回退 220，与 Rust 默认值同口径） */
const sidebarWidth = computed(() =>
  clampSidebarWidth(sidebarWidthDraft.value ?? store.state.config.sidebar_width ?? 220),
)

function clampSidebarWidth(v: number): number {
  return Math.min(SIDEBAR_MAX_W, Math.max(SIDEBAR_MIN_W, Math.round(v)))
}

const sbResizing = ref(false)
/** 拖拽起点：按下时指针 x 与当时宽度，位移量叠加在起点宽度上（避免每帧累积误差） */
let sbDrag: { startX: number; startW: number } | null = null

function onSbResizeStart(e: PointerEvent) {
  if (e.button !== 0 || sidebarCollapsed.value) return
  e.preventDefault()
  sbDrag = { startX: e.clientX, startW: sidebarWidth.value }
  sidebarWidthDraft.value = sidebarWidth.value
  sbResizing.value = true
  document.body.classList.add('sb-resizing')
  window.addEventListener('pointermove', onSbResizeMove)
  window.addEventListener('pointerup', onSbResizeEnd, { once: true })
  window.addEventListener('pointercancel', onSbResizeEnd, { once: true })
}

function onSbResizeMove(e: PointerEvent) {
  if (!sbDrag) return
  sidebarWidthDraft.value = clampSidebarWidth(sbDrag.startW + (e.clientX - sbDrag.startX))
}

function onSbResizeEnd() {
  window.removeEventListener('pointermove', onSbResizeMove)
  window.removeEventListener('pointerup', onSbResizeEnd)
  window.removeEventListener('pointercancel', onSbResizeEnd)
  document.body.classList.remove('sb-resizing')
  sbResizing.value = false
  const w = sidebarWidthDraft.value
  sbDrag = null
  sidebarWidthDraft.value = null
  // 松手才落盘一次：宽度没变（原地点击）不产生无谓写盘
  if (w != null && w !== store.state.config.sidebar_width) {
    void store.setSidebarWidth(w).catch(() => showToast('侧栏宽度没能保存，请重试'))
  }
}
onBeforeUnmount(() => {
  window.removeEventListener('pointermove', onSbResizeMove)
  window.removeEventListener('pointerup', onSbResizeEnd)
  window.removeEventListener('pointercancel', onSbResizeEnd)
  document.body.classList.remove('sb-resizing')
})

// ---- 收起态扩展组的 hover 名称气泡（方案 B，预览 docs/mockups/sidebar-pinned-ext-options.html）----
// 扩展组改为内部滚动（overflow-y:auto）后，::after 气泡会被滚动容器裁掉（历史坑），
// 本组禁用 CSS 气泡、改 JS fixed 浮层：贴图标行右缘垂直居中；300ms 延迟防快速扫过闪烁，
// 滚轮滚动（@scroll）/切收起态/移出图标即隐藏
const sbTip = ref<{ text: string; x: number; y: number } | null>(null)
let sbTipTimer: number | undefined

function showSbTip(name: string, e: MouseEvent) {
  if (!sidebarCollapsed.value) return
  const r = (e.currentTarget as HTMLElement).getBoundingClientRect()
  if (sbTipTimer !== undefined) window.clearTimeout(sbTipTimer)
  sbTipTimer = window.setTimeout(() => {
    sbTipTimer = undefined
    sbTip.value = { text: name, x: r.right + 12, y: r.top + r.height / 2 }
  }, 300)
}

function hideSbTip() {
  if (sbTipTimer !== undefined) {
    window.clearTimeout(sbTipTimer)
    sbTipTimer = undefined
  }
  sbTip.value = null
}

watch(sidebarCollapsed, hideSbTip)
onUnmounted(hideSbTip)

// ---- ⋯更多：全部固定扩展的名称索引菜单（A+B 混合，仅收起态）----
// 滚动条负责「逐个翻」，菜单负责「按名直达」。左键打开：必须 stopPropagation——
// ContextMenu 的 globalClose 挂在 window click 上，冒泡过去会当场关掉刚开的菜单；
// 同时先撤其它两个菜单实例，避免「⋯ 点开时旧菜单还挂着」的双菜单态
const sbExtListMenu = ref<{ x: number; y: number } | null>(null)

/** 收起态细条里「已露出」的扩展 id：顶边落在首屏可视高度内的都算已展示
 *  （半截露出的也算——它确实在细条里可见），⋯菜单只列完全被裁掉的，不与细条重复 */
function stripVisibleExtIds(): Set<string> {
  const list = extListEl.value
  const ids = new Set<string>()
  if (!list || !sidebarCollapsed.value) return ids
  const listTop = list.getBoundingClientRect().top
  const limit = list.clientHeight
  list.querySelectorAll<HTMLButtonElement>(':scope > .sidebar-nav-item').forEach((el) => {
    // rect 差值 + scrollTop = 项在内容流里的顶部偏移（与滚动位置无关的「首屏」口径）
    const top = el.getBoundingClientRect().top - listTop + list.scrollTop
    const id = el.dataset.extId
    if (top < limit && id !== undefined) ids.add(id)
  })
  return ids
}

const sbExtListMenuItems = computed<ContextMenuItem[]>(() => {
  if (!sbExtListMenu.value) return []
  const shown = stripVisibleExtIds()
  return sidebarExtensions.value
    .filter((ext) => !shown.has(ext.id))
    .map((ext) => ({
      label: ext.name,
      icon: { src: ext.icon ? iconSrc(ext.icon) : undefined },
      onClick: () => openSidebarExtension(ext),
    }))
})

function openSbExtListMenu(e: MouseEvent) {
  e.stopPropagation()
  hideSbTip()
  sidebarExtMenu.value = null
  dashboardContextMenu.value.visible = false
  sbExtListMenu.value = { x: e.clientX, y: e.clientY }
}

// ---- ⋯按钮的显隐口径（用户约定）：图标列放得下（无溢出）就不显示三点；放不下才显示，
// 且图标列保持被裁的原样（露出放得下的部分），不展开全部。用 ResizeObserver 实测列表
// scrollHeight vs clientHeight；⚠️ 判定「高度够不够」要把 ⋯ 按钮自身占的 40px+6px 让出去
// 再算——否则按钮挤出来的溢出会让自己常驻（自证循环）。46 = 按钮高 40 + 间距 6（均 CSS 常量）
const extListEl = ref<HTMLElement | null>(null)
const collapsedExtOverflow = ref(false)
let extListRO: ResizeObserver | null = null

function measureExtOverflow() {
  const el = extListEl.value
  if (!el || !sidebarCollapsed.value) {
    collapsedExtOverflow.value = false
    return
  }
  const allowance = collapsedExtOverflow.value ? 46 : 0
  collapsedExtOverflow.value = el.scrollHeight > el.clientHeight + allowance
}

watch(extListEl, (el, prev) => {
  if (!extListRO) extListRO = new ResizeObserver(measureExtOverflow)
  if (prev) extListRO.unobserve(prev)
  if (el) extListRO.observe(el)
  void nextTick(measureExtOverflow)
})
// 扩展数量增减 / 收起切换都会改 scrollHeight 或可用高度：DOM 更新完再实测
watch(
  () => sidebarExtensions.value.length,
  () => void nextTick(measureExtOverflow),
)
watch(sidebarCollapsed, () => void nextTick(measureExtOverflow))
onUnmounted(() => {
  extListRO?.disconnect()
  extListRO = null
})

function openPromptManage() {
  promptManageVisible.value = true
}

function openNotes() {
  activeView.value = 'notes'
}
function openSuda() {
  activeView.value = 'suda'
}
// 待办概览卡 / 待办卡标题栏的「打开待办视图」：进独立的待办视图（标签筛选、月/周日历、周期待办）
function openTodo() {
  activeView.value = 'todos'
}

// ---- 工作台自定义布局（12 列单元格网格，模块库两栏编辑器） ----
const layout = useDashboardLayout()

// 模块 id → 组件 + props 映射（含原「中上可切换」的 5 个独立模块）
const dashCardComponents: Record<string, Component> = {
  clock: ClockCard,
  weather: WeatherCard,
  sysmon: SysMonitorCard,
  sticky1: StickyCard,
  sticky2: StickyCard,
  diary: DiaryCard,
  notes: NotesOverviewCard,
  todo_overview: TodoOverviewCard,
  resources: ResourcesOverviewCard,
  suda1: SudaCustomCard,
  suda2: SudaCustomCard,
  suda3: SudaCustomCard,
  suda4: SudaCustomCard,
  countdown: CountdownCard,
  prompts: PromptBoxCard,
  todo: TodoCard,
  calendar: TodoCalendarCard,
  recent: RecentBar,
}

function dashCardComponent(id: string): Component {
  // 扩展 module：id 形如 ext:<扩展id>，用 iframe 渲染其 module 入口（复用桥 API）
  if (id.startsWith('ext:')) return ExtensionView
  return dashCardComponents[id] ?? ClockCard
}

function dashCardProps(p: DashPlacement): Record<string, unknown> {
  const id = p.id
  if (id.startsWith('ext:')) {
    const extId = id.slice('ext:'.length)
    return {
      extId,
      surface: 'module',
      variant: p.variant ?? dashVariantDef(id)?.id ?? null,
      onOpenSurface: (surface: string) => openExtensionSurface(extId, surface),
      // 扩展 module 卡片也有宿主表头（标题 = 自定义标题 ?? manifest.name），与内置模块一致
      ...titleProps(p),
      // 扩展卡没有内置文案兜底，标题给宿主侧解析后的值
      title: dashPlacementTitle(p),
    }
  }
  switch (id) {
    case 'clock':
      return { variant: p.variant }
    case 'weather':
      return { variant: p.variant }
    case 'sticky1':
      return { slot: 1, ...titleProps(p) }
    case 'sticky2':
      return { slot: 2, ...titleProps(p) }
    case 'notes':
      return { onOpenDetail: openNotes, ...titleProps(p) }
    case 'todo_overview':
      return { onOpenDetail: openTodo, ...titleProps(p) }
    case 'resources':
      return { onOpenDetail: openSuda, ...titleProps(p) }
    case 'suda1':
    case 'suda2':
    case 'suda3':
    case 'suda4':
      return {
        slotId: id,
        ...titleProps(p),
        onConfigure: () => {
          sudaCustomEditId.value = id
        },
      }
    case 'prompts':
      return { onOpenManage: openPromptManage, ...titleProps(p) }
    case 'todo':
      return { highlightId: highlightTodoId.value, onOpenDetail: openTodo, ...titleProps(p) }
    case 'calendar':
      return { onOpenDetail: openTodo, ...titleProps(p) }
    case 'countdown':
      return { sizeW: p.w, sizeH: p.h, ...titleProps(p) }
    case 'sysmon':
    case 'diary':
    case 'recent':
      return { ...titleProps(p) }
    default:
      return {}
  }
}

/** 卡片标题相关 props：title = 自定义标题（缺省由卡片回退内置文案），hideTitle = 关闭标题行 */
function titleProps(p: DashPlacement): { title?: string; hideTitle: boolean } {
  return { title: p.title, hideTitle: dashPlacementHideTitle(p) }
}

// 主界面行高按「总行数均分可用高度」自适应（1fr），窗口缩放/分辨率变化只改每格像素值、
// 卡片占格比例不变 → 不滚动、不留白、不因缩放而错位
const dashGridRows = computed(() => {
  let m = 1
  for (const p of layout.placements.value) {
    m = Math.max(m, p.y + p.h)
  }
  return m
})

function dashCellStyle(p: DashPlacement) {
  return {
    gridColumn: `${p.x + 1} / span ${p.w}`,
    gridRow: `${p.y + 1} / span ${p.h}`,
  }
}

function openLayoutEditor() {
  dashboardContextMenu.value.visible = false
  activeView.value = 'layout-editor'
}

// ---- 工作台右键菜单：空白处打开布局入口，卡片内的输入/按钮保留自身交互 ----
const dashboardContextMenu = ref<{
  visible: boolean
  x: number
  y: number
  items: ContextMenuItem[]
}>({
  visible: false,
  x: 0,
  y: 0,
  items: [],
})

function restoreDashboardPreset(index: number) {
  const preset = layout.layoutPresets.value[index]
  if (!preset) return
  if (layout.restoreLayoutPreset(index)) {
    showToast(`已恢复布局「${preset.name}」`)
  } else {
    showToast(`布局「${preset.name}」已失效，请重新保存`)
  }
}

function openDashboardContextMenu(e: MouseEvent) {
  const target = e.target as HTMLElement | null
  // 右键工作台中的按钮、输入框或可编辑区域时，不抢宿主控件的上下文行为。
  if (target?.closest('button, input, textarea, select, a, [contenteditable="true"]')) return
  e.preventDefault()

  const items: ContextMenuItem[] = [
    { label: '自定义布局', onClick: openLayoutEditor },
  ]
  if (layout.layoutPresets.value.length > 0) {
    items.push(
      ...layout.layoutPresets.value.map((preset, index) => ({
        label: `恢复「${preset.name}」`,
        dividerBefore: index === 0,
        onClick: () => restoreDashboardPreset(index),
      })),
    )
  }
  if (layout.hasSavedDefault.value) {
    items.push({
      label: '恢复默认布局',
      dividerBefore: layout.layoutPresets.value.length === 0,
      onClick: () => {
        if (layout.restoreDefaultLayout()) showToast('已恢复默认布局')
        else showToast('默认布局已失效，请重新保存')
      },
    })
  }

  // ContextMenu 在 window 上监听右键用于关闭旧菜单，延迟一拍可避免刚打开就被全局监听关掉。
  setTimeout(() => {
    dashboardContextMenu.value = { visible: true, x: e.clientX, y: e.clientY, items }
  }, 0)
}

// ---- 启动加载：数据就绪后隐藏欢迎页（窗口已改为启动即显示） ----
// 欢迎页至少展示 2.2s：本地数据库很小，数据可能几十毫秒就加载完，
// 若不保底，淡出会发生在首帧绘制之前，用户根本看不到欢迎页
const bootStartAt = performance.now()
const BOOT_MIN_MS = 2200
const BOOT_MAX_MS = 4000

onMounted(async () => {
  // 设置页与待办视图 chunk 空闲预热：点进去时直接命中模块缓存，不再出现加载空白。
  // （设置页内部也按大类分包 + 占位 + 悬停预取，见 SettingsView.vue 头部说明）
  const warmSettings = () => {
    void import('../components/SettingsView.vue')
    void import('../components/TodoView.vue')
  }
  const idle = (
    window as unknown as {
      requestIdleCallback?: (cb: () => void, opts?: { timeout: number }) => void
    }
  ).requestIdleCallback
  if (idle) idle(warmSettings, { timeout: 3000 })
  else window.setTimeout(warmSettings, 1500)

  store.loadInitialData().finally(() => {
    store.startOnlineMonitor()
    const wait = Math.max(0, BOOT_MIN_MS - (performance.now() - bootStartAt))
    setTimeout(hideBootSplash, wait)
  })
  // 常驻扩展「随应用启动」：主窗就绪后错峰挂载（内部延迟触发，fire 时按当时配置现算）
  scheduleKeepAliveAutostart()
  // 标题栏小部件：开始监听 Rust 转发的 titlebar-widget-changed（常驻闸在读 keepAliveRunning）
  titlebar.start()
  // 兜底：无论数据是否加载成功，最多 4s 后隐藏欢迎页，避免一直遮挡
  setTimeout(hideBootSplash, BOOT_MAX_MS)
  // 浮窗便签还原/删除后，主窗口实时同步便签与脱离状态
  if (isTauri()) {
    // 速达网页内嵌面板打开请求（store.launchResource 派发，DOM 事件免视图状态跨层传递）
    window.addEventListener('suda-open-web-panel', onSudaWebPanelEvent)
    /** 单条监听注册失败（桥未就绪等）不能中断启动流程：
     *  裸 await 的任一 reject 会让其后所有监听与抽屉还原都不再执行。 */
    const on = async <T,>(ev: string, cb: (e: { payload: T }) => void) => {
      try {
        return await listen<T>(ev, cb)
      } catch {
        return null
      }
    }
    void refreshInstalledExtensions()
    unlistenStickies = await on('stickies-changed', () => {
      store.refreshStickies()
    })
    // 倒计时到点：toast 提示 + 刷新列表（浮窗水罐同步）
    unlistenCountdownFired = await on<Countdown>('countdown-fired', (e) => {
      const name = e.payload?.name ?? ''
      showToast(name ? `「${name}」时间到` : '倒计时时间到')
      if (store.state.config.countdown_sound) {
        playChime()
      }
      void store.refreshCountdowns()
    })
    // ticker 顺延 / 创建更新后同步
    unlistenCountdownsChanged = await on('countdowns-changed', () => {
      void store.refreshCountdowns()
    })
    // 剪贴板浮层「存为速记 / 加入提示词库」后，主窗口实时刷新列表
    unlistenNotesChanged = await on('notes-changed', () => {
      void store.refreshNotes()
    })
    unlistenSnippetsChanged = await on('snippets-changed', () => {
      void store.loadSnippets()
    })
    unlistenTodosChanged = await on('todos-changed', () => {
      void store.refreshTodos()
    })
    // 待办标签定义/关联被外部（扩展桥）改动后刷新
    unlistenTodoTagsChanged = await on('todo-tags-changed', () => {
      void store.refreshTodoTags()
    })
    // 待办提醒到点：按条目的提醒方式门控（右下角通知卡由后端按模式发；''=popup 历史行为）
    // popup/both → toast；sound/both → WebAudio 提示音（倒计时同款，仅主窗播放避免多窗重音）
    unlistenTodoRemind = await on<Todo>('todo-remind', (e) => {
      const t = e.payload
      const mode = t?.remind_notify_mode === 'both' || t?.remind_notify_mode === 'sound' ? t.remind_notify_mode : 'popup'
      if (mode !== 'popup') playChime()
      if (mode !== 'sound') {
        const title = t?.title ?? ''
        showToast(title ? `待办提醒：「${title}」` : '待办提醒时间到')
      }
    })
    // 桌面悬浮球动作（ADR 0004）：切视图 / 新建速记
    // （Rust trigger 已先显示主窗口；剪贴板 act:clipboard、全局搜索 act:search 都在
    //   Rust 侧直呼各自浮层，不经这里——所以本监听收不到那两个 id）
    unlistenBallAction = await on<string>('floating-ball-action', (e) => {
      const id = e.payload ?? ''
      if (id.startsWith('view:')) {
        const v = id.slice(5)
        if (v === 'chat') {
          // 悬浮球「AI 对话」= 切到侧栏视图（纯切换，不再顺带开抽屉；
          // 独立窗模式下 Rust 侧直接唤起小窗，根本不经这里）。
          // 走 enterChatView 收抽屉并切到 view 形态（同一常驻实例，见约定 33）
          enterChatView()
        } else {
          activeView.value = v as ViewId
        }
      } else if (id === 'act:note') {
        void onCreateNote()
      }
    })
    // 独立对话窗「模型设置/去兑换」入口：唤出主窗并定位到设置页（载荷 = ai / account 分类）
    unlistenOpenChatSettings = await on('open-chat-settings', (e) => {
      if (e.payload === 'account') onOpenAccountSettings()
      else onOpenChatSettings()
    })
    // macOS 原生应用菜单「设置…」（⌘,）：Rust 侧先显示主窗，再广播本事件；
    // 从任意视图都切到设置 → 常规（主窗常驻，监听在启动时即已挂好）
    unlistenMenuOpenSettings = await on('menu-open-settings', () => {
      openSettingsFromMenu()
    })
    // 搜索快捷键（全局注册，Rust 分发）**不在主窗监听**：Rust 侧直接唤起独立的
    // 搜索浮窗（search_window::toggle），主窗可以一直藏着。若这里也监听同名事件
    // 去 toggle 内嵌弹窗，会与浮窗双触发、两次 toggle 相互抵消（表现「按了没反应」）。
    // 主窗只负责接收浮窗转发过来的「打开某个结果」请求（见下方 open-search-*）。
    unlistenSearchOpenNote = await on<number>('open-search-note', (e) => {
      if (typeof e.payload === 'number') void revealSearchNote(e.payload)
    })
    unlistenSearchOpenTodo = await on<number>('open-search-todo', (e) => {
      if (typeof e.payload === 'number') onOpenTodoPayload(e.payload)
    })
    // 浮窗选中的是设置项结果：亮主窗（后端已做）后切到对应设置分区
    unlistenSearchOpenSettings = await on<string>('open-search-settings', (e) => {
      if (typeof e.payload === 'string') onOpenSettings(e.payload)
    })
    // 浮窗选中的是扩展结果：亮主窗（后端已做）后按该扩展的打开方式打开
    unlistenSearchOpenExtension = await on<string>('open-search-extension', (e) => {
      if (typeof e.payload === 'string') onOpenSearchExtension(e.payload)
    })
    // 浮窗选中的是「软件内面板」网页资源：面板是主窗的子 webview，只能主窗接手
    unlistenSearchOpenWebPanel = await on<{ id: number; url: string; name: string }>(
      'open-suda-web-panel',
      (e) => {
        const d = e.payload
        if (d && typeof d.id === 'number') openSudaWebPanel(d)
      },
    )
    // AI 对话快捷键（全局注册，Rust 分发）：与抽屉/独立窗口形态分流共用 toggleChat
    unlistenChatShortcut = await on('chat-shortcut', () => {
      toggleChat()
    })
    // 速记快捷键（全局注册，Rust 分发）：唤起主窗（Rust 侧 show_window）→ 切速记视图 → 聚焦新建
    unlistenNotesShortcut = await on('notes-shortcut', () => {
      void onCreateNote()
    })
    // 扩展页「去授权」跳转（桥 API xhub.openPermissions）：切到扩展中心并打开该扩展的
    // 设置弹窗（权限管理所在处）。payload = 扩展 id
    unlistenOpenExtSettings = await on<string>('open-extension-settings', (e) => {
      if (e.payload) openExtensionSettings(e.payload)
    })
    // 扩展快捷键命中（Rust ext_shortcut.rs 分发；Rust 侧已负责亮主窗 / 开独立窗）：
    // window 形态由扩展独立窗自己投递（另一个 WebView 上下文，主窗投递不到）；
    // view / drawer 在这里打开形态（已打开则只切视图不重载）并把「哪个动作被按了」投给 iframe，
    // 帧还没活就入队、由 useExtensionFrame 在首条桥消息后补投
    unlistenExtShortcut = await on<ExtShortcutFired>('ext-shortcut', (e) => {
      const p = e.payload
      if (!p || p.surface === 'window') return
      // 后台动作：不打开任何形态、只投事件。独立窗存在就归独立窗（另一个 WebView 上下文）处理，
      // 一条事件只投一处；这里没有任何活帧就丢弃 + 右下角通知——入队等下次打开再补投会变成「过期快捷键」
      if (p.surface === 'background') {
        if (p.windowOpen) return
        const bgPayload = { action: p.actionId, surface: p.surface }
        if (hasLiveExtensionFrame(p.extId)) sendEventToExtension(p.extId, 'shortcut', bgPayload, 'background')
        else void tauriApi.extensionShortcutNotRunning(p.extName, p.title)
        return
      }
      const live = hasLiveExtensionFrame(p.extId, VALID_EXT_SURFACES.has(p.surface) ? p.surface : 'view')
      openExtensionSurface(p.extId, p.surface, { reuse: true })
      const payload = { action: p.actionId, surface: p.surface }
      if (live) sendEventToExtension(p.extId, 'shortcut', payload, p.surface)
      else queueExtensionEvent(p.extId, 'shortcut', payload, p.surface)
    })
    // 形态切换（设置里的开关 / 独立窗侧改动）：切到独立窗口时收起内嵌抽屉，二者互斥
    unlistenChatMode = await on<boolean>('chat-window-mode', (e) => {
      if (e.payload && chatOpen.value) {
        chatOpen.value = false
        persistChatPanelSize()
      }
    })
    // GIF 录制完成（recorder.rs）：toast 提示 + 打开所在文件夹（主窗可见时；不可见时有控制条已保存态兜底）
    unlistenRecorderDone = await on<RecorderResult>('recorder-done', (e) => {
      const r = e.payload
      if (!r) return
      const kb = (r.size_bytes / 1024).toFixed(1)
      showToast(`GIF 已保存（${r.frames} 帧，${kb} KB）`, { label: '打开文件夹', onClick: () => void tauriApi.recorderReveal(r.path) })
    })
    // GIF 收尾失败（recorder.rs）：主窗 toast 说明原因，别让用户只看到控制条闪一下
    unlistenRecorderError = await on<string>('recorder-error', (e) => {
      if (!e.payload) return
      showToast(`GIF 保存失败：${e.payload}`)
    })
    // 截图完成（recorder.rs）：轻 toast「已复制」（不落盘，无「打开文件夹」；不用右下角系统通知）
    unlistenShotDone = await on<{ message: string; size_bytes: number; width: number; height: number }>('shot-done', (e) => {
      const p = e.payload
      if (!p) return
      showToast(p.message)
    })
  }
  // 浏览器预览没有全局快捷键：保留应用内 Ctrl+K / Ctrl+Shift+K 兜底。
  // 桌面端一律走全局注册 + 事件分发（在这里注册应用内监听会与全局事件双触发、
  // 两次 toggle 相互抵消，表现为「按了没反应」）
  if (!isTauri()) {
    window.addEventListener('keydown', onSearchKeydown)
    window.addEventListener('keydown', onChatKeydown)
  }
  await restoreChatPanel()
  // 点击抽屉外部收起（捕获阶段，覆盖 main-area / 标题栏 / 侧边栏等一切抽屉外区域）
  document.addEventListener('pointerdown', onDocPointerDown, true)
  // ESC 关闭面板（浏览器预览同样生效；收进托盘只在 Tauri 环境执行）
  window.addEventListener('keydown', onMainEscape)
})

let unlistenStickies: (() => void) | null = null
let unlistenCountdownFired: (() => void) | null = null
let unlistenCountdownsChanged: (() => void) | null = null
let unlistenNotesChanged: (() => void) | null = null
let unlistenSnippetsChanged: (() => void) | null = null
let unlistenTodosChanged: (() => void) | null = null
let unlistenTodoTagsChanged: (() => void) | null = null
let unlistenTodoRemind: (() => void) | null = null
let unlistenBallAction: (() => void) | null = null
let unlistenOpenChatSettings: (() => void) | null = null
let unlistenMenuOpenSettings: (() => void) | null = null
let unlistenSearchOpenNote: (() => void) | null = null
let unlistenSearchOpenTodo: (() => void) | null = null
let unlistenSearchOpenSettings: (() => void) | null = null
let unlistenSearchOpenExtension: (() => void) | null = null
let unlistenSearchOpenWebPanel: (() => void) | null = null
let unlistenChatShortcut: (() => void) | null = null
let unlistenNotesShortcut: (() => void) | null = null
let unlistenOpenExtSettings: (() => void) | null = null
let unlistenExtShortcut: (() => void) | null = null
let unlistenChatMode: (() => void) | null = null
let unlistenRecorderDone: (() => void) | null = null
let unlistenRecorderError: (() => void) | null = null
let unlistenShotDone: (() => void) | null = null

onUnmounted(() => {
  store.stopOnlineMonitor()
  unlistenStickies?.()
  unlistenCountdownFired?.()
  unlistenCountdownsChanged?.()
  unlistenNotesChanged?.()
  unlistenSnippetsChanged?.()
  unlistenTodosChanged?.()
  unlistenTodoTagsChanged?.()
  unlistenTodoRemind?.()
  unlistenBallAction?.()
  unlistenOpenChatSettings?.()
  unlistenMenuOpenSettings?.()
  unlistenSearchOpenNote?.()
  unlistenSearchOpenTodo?.()
  unlistenSearchOpenSettings?.()
  unlistenSearchOpenExtension?.()
  unlistenSearchOpenWebPanel?.()
  unlistenChatShortcut?.()
  unlistenNotesShortcut?.()
  unlistenOpenExtSettings?.()
  unlistenExtShortcut?.()
  unlistenChatMode?.()
  unlistenRecorderDone?.()
  unlistenRecorderError?.()
  unlistenShotDone?.()
  window.removeEventListener('suda-open-web-panel', onSudaWebPanelEvent)
  window.removeEventListener('keydown', onSearchKeydown)
  window.removeEventListener('keydown', onChatKeydown)
  document.removeEventListener('pointerdown', onDocPointerDown, true)
  window.removeEventListener('keydown', onMainEscape)
})

function hideBootSplash() {
  const el = document.getElementById('boot-splash')
  if (el && !el.classList.contains('hide')) {
    el.classList.add('hide')
    setTimeout(() => el.remove(), 450)
  }
}

// ---- 笔记选中与操作（三栏视图挂 SpeednoteView，选择/删除/回收站在视图内部管理；
// 这里只保留外部入口：悬浮球新建、全局搜索跳转、热键直达） ----
const highlightTodoId = ref<number | null>(null)

const speednoteRef = ref<{ openNote: (id: number) => void; createNote: () => void } | null>(null)

/** 等速记视图就绪（异步 chunk + 挂载），最多 ~1.5s；未就绪返回 null（调用方静默放弃） */
async function waitSpeednoteReady() {
  activeView.value = 'notes'
  await nextTick()
  for (let i = 0; i < 30; i++) {
    if (speednoteRef.value) return speednoteRef.value
    await new Promise((r) => setTimeout(r, 50))
  }
  return null
}

async function onCreateNote() {
  // 悬浮球等入口触发时可能停在其它视图：新建后必须切到速记页，否则只见新建不见页面
  const view = await waitSpeednoteReady()
  view?.createNote()
}

// ---- 全局搜索 / 设置 ----
// 真桌面里搜索走**独立浮窗**（search 窗，热键直达、不弹主窗）；这里的 searchVisible
// 只服务浏览器预览（没有全局热键，退化成主窗内遮罩弹窗）与「打开结果后的清理」。
const searchVisible = ref(false)
const promptManageVisible = ref(false)
// 正在配置内容的工作台「自定义速达」槽位 id（suda1..suda4；null = 弹窗关闭）
const sudaCustomEditId = ref<string | null>(null)
const settingsSection = ref('')
// macOS 应用菜单「设置…」的重挂载计数：SettingsView 只在 onMounted 读一次 initialSection，
// 已在设置页别的大类时单改 settingsSection 不会生效，靠换 key 强制它重新挂载落到「常规」
const settingsMenuNonce = ref(0)

function onOpenTodo(t: Todo) {
  searchVisible.value = false
  highlightTodoId.value = t.id
  activeView.value = 'dashboard'
}

/** 浮窗转发过来的「打开待办」：载荷只有 id，语义与 onOpenTodo 相同 */
function onOpenTodoPayload(id: number) {
  searchVisible.value = false
  highlightTodoId.value = id
  activeView.value = 'dashboard'
}

/** 浮窗 / 内嵌搜索的「打开设置项」结果：深链到设置对应分区（口径同 onOpenChatSettings） */
function onOpenSettings(section: string) {
  searchVisible.value = false
  settingsSection.value = section
  activeView.value = 'settings'
}

/** 浮窗 / 内嵌搜索的「打开扩展」结果：按该扩展的打开方式打开（口径同扩展中心行 ▶） */
function onOpenSearchExtension(id: string) {
  searchVisible.value = false
  const ext = installedExtensions.value.find((e) => e.id === id)
  if (ext) {
    onOpenExtension(ext)
    return
  }
  // 列表里找不到（理论不会，扩展列表启动即加载）：退到扩展中心兜底
  activeView.value = 'extensions'
}

/** 浮窗转发过来的「打开笔记」：切速记视图后选中该笔记 */
async function revealSearchNote(id: number) {
  searchVisible.value = false
  const view = await waitSpeednoteReady()
  view?.openNote(id)
}

/** 三个搜索入口的统一切口：真桌面弹独立浮窗，浏览器预览退回主窗内弹窗 */
function toggleSearch() {
  if (isTauri()) {
    void tauriApi.searchWindowToggle().catch(() => {})
    return
  }
  searchVisible.value = !searchVisible.value
}

function onSearchKeydown(e: KeyboardEvent) {
  if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'k') {
    e.preventDefault()
    toggleSearch()
  }
}

// ---- AI 对话抽屉（支持上下左右四个方位）----
// ChatPanel 常驻单实例（约定 33）：首次打开抽屉/进视图才挂载（保持异步分包的启动性能），
// 之后只做 v-show 显隐绝不卸载——流式回复、回合时间线、输入草稿在收抽屉/切视图期间全保留
const chatPanelAlive = ref(false)
const chatOpen = ref(false)
// 常驻实例的模板 ref：ChatSessionSidebar 经 props 驱动会话列表（defineExpose 的 ref 属性访问时自动解包）。
// ChatPanel 经 defineAsyncComponent 分包，expose 类型取自组件本体（type import 不影响分包）
const chatPanelRef = ref<InstanceType<typeof ChatPanelComponent> | null>(null)
const chatWidth = ref(420)
const chatHeight = ref(380)
// 方位取自配置（设置页可切换），default 回退右侧
const chatSide = computed(() => (store.state.config.chat_panel_side || 'right') as 'left' | 'right' | 'top' | 'bottom')
// 左右方位用宽度、上下方位用高度（传给 dock 布局）
const chatDockStyle = computed(() =>
  chatSide.value === 'top' || chatSide.value === 'bottom'
    ? { height: chatHeight.value + 'px', width: '100%' }
    : { width: chatWidth.value + 'px', height: '100%' },
)

// chat-dock 显隐该放什么过渡（约定 33）：drawer = 抽屉开合的方位滑入/滑出；
// fade = 进「AI 助手」视图的淡入；none = 离开视图直接切（2026-10-31 修：Transition 的
// name 在 leave 触发时 activeView 已是目标视图，按 `activeView === 'chat'` 计算会错放成
// 抽屉滑出——表现为「从 AI 助手切走时整个面板收拢成抽屉」。所以按「这次显隐是什么语义」
// 在 watcher（pre，先于重渲染触发 leave）里定，而不是在模板上按当前视图算）
const chatDockAnim = ref<'drawer' | 'fade' | 'none'>('drawer')
// view 形态的视觉锁（class / mode / 会话侧栏都跟它走，不跟 activeView 走）：
// Transition 隐藏要等 nextFrame 帧延迟（display:none 约 1~2 帧后才生效），而 class
// 翻转是当帧生效——离开视图时若立即翻回 dock，会先闪现一帧右侧抽屉再消失
// （2026-10-31 修）。所以离开方向等 @after-leave（已隐藏）再翻回，进场方向在
// watcher（pre，先于渲染）里提前翻好
const chatViewVisual = ref(false)
watch([chatOpen, activeView], ([openNow, viewNow], [openPrev]) => {
  if (viewNow === 'chat') {
    chatViewVisual.value = true
  } else if (openNow !== openPrev) {
    // 抽屉开合（含 view 形态直接开抽屉的改道）：当帧翻回 dock 形态
    chatViewVisual.value = false
  }
  // chatOpen 动了的显隐（无论哪一处关抽屉）都是抽屉语义；只有视图进出才单独分类
  chatDockAnim.value =
    openNow !== openPrev ? 'drawer' : viewNow === 'chat' ? 'fade' : 'none'
})
const chatDockTransition = computed(() => {
  if (chatDockAnim.value === 'drawer') return `chat-drawer-${chatSide.value}`
  return chatDockAnim.value === 'fade' ? 'chat-layer-fade' : ''
})
// leave 结束（元素已 display:none）才解除视觉锁；若 leave 被「立即重开抽屉」打断
// 不会触发 after-leave，由 watcher 的抽屉分支兜底翻回
function onChatDockAfterLeave() {
  if (activeView.value !== 'chat' && !chatOpen.value) chatViewVisual.value = false
}

function toggleChat() {
  // 独立窗口形态（设置「AI 助手 → 以独立窗口打开」决定，与内嵌抽屉互斥）：
  // 唤起/收起后端常驻的对话小窗，抽屉状态不参与
  if (isTauri() && store.state.config.chat_window_mode) {
    void tauriApi.chatWindowToggle().catch(() => {})
    return
  }
  // 抽屉打开方向若正处于「AI 助手」视图：先离开视图再开抽屉——同一常驻实例的
  // view 形态占满主区，开抽屉前回到工作台才有抽屉滑入的落点。关闭方向不参与
  if (!chatOpen.value && activeView.value === 'chat') {
    activeView.value = 'dashboard'
  }
  chatPanelAlive.value = true
  chatOpen.value = !chatOpen.value
  // 窗口开关状态不持久化：重启后始终默认收起，仅保存尺寸
  persistChatPanelSize()
}

function persistChatPanelSize() {
  if (!isTauri()) return
  void tauriApi.setChatPanel(chatWidth.value, chatHeight.value, chatOpen.value)
}

function onChatToggle() {
  toggleChat()
}

// 面板「去配置大模型 / 模型设置」：跳转设置页并定位到 AI 助手 → 供应商子项
function onOpenChatSettings() {
  settingsSection.value = 'providers'
  if (chatOpen.value) toggleChat()
  activeView.value = 'settings'
}

// 面板积分徽标 / 「积分不足」卡片的「去兑换」：跳转设置页并定位到账号分类
function onOpenAccountSettings() {
  settingsSection.value = 'account'
  if (chatOpen.value) toggleChat()
  activeView.value = 'settings'
}

/** macOS 原生应用菜单「设置…」（⌘,）→ 设置页「常规」。
 *  Rust 侧已先 show_window 再 emit menu-open-settings；这里负责切视图 + 定位分区。 */
function openSettingsFromMenu() {
  searchVisible.value = false
  if (chatOpen.value) toggleChat()
  settingsSection.value = 'general'
  settingsMenuNonce.value++
  activeView.value = 'settings'
}

/** 设置 → 扩展中心（本机源码目录的增删都在那里） */
function onOpenExtensionsView() {
  activeView.value = 'extensions'
}

/** 扩展中心「我的扩展」→「点击跳转」：跳设置页并定位到 Skills 分区（装扩展开发 Skill 的入口） */
function onOpenSkillsSettings() {
  settingsSection.value = 'skills'
  activeView.value = 'settings'
}

// ---- 扩展设置弹窗跳转（扩展页 xhub.openPermissions 的「去授权」落点） ----
// ExtensionCenter 不在 DOM 时（正看某个扩展的 view）无法直接弹它的设置弹窗：
// 这里切到扩展中心，把「要打开哪个扩展的设置」经 prop 递进去，列表加载完即弹。
const extensionSettingsJump = ref<{ id: string; nonce: number } | null>(null)
let extensionSettingsNonce = 0

function openExtensionSettings(extId: string) {
  extensionSettingsJump.value = { id: extId, nonce: ++extensionSettingsNonce }
  if (activeView.value !== 'extensions') activeView.value = 'extensions'
}

async function restoreChatPanel() {
  if (!isTauri()) return
  try {
    const [w, h] = await tauriApi.getChatPanel()
    chatWidth.value = w
    chatHeight.value = h
    // 启动时始终默认收起（开关状态不持久化）
    chatOpen.value = false
  } catch {
    // 忽略：命令未就绪时保持默认收起
  }
}

// 拖拽改尺寸后由 ChatPanel 回调同步本地状态（宽度/高度根据当前方位取对应值）
function onChatPanelResized(w: number, h: number) {
  chatWidth.value = w
  chatHeight.value = h
}

function onChatKeydown(e: KeyboardEvent) {
  if ((e.ctrlKey || e.metaKey) && e.shiftKey && e.key.toLowerCase() === 'k') {
    e.preventDefault()
    toggleChat()
  }
}

// ---- 点击抽屉外部收起（仅内嵌抽屉形态；独立小窗有自己的关闭逻辑）----
function closeChatDrawer() {
  if (!chatOpen.value) return
  chatOpen.value = false
  persistChatPanelSize()
}

// ---- ESC 关闭：就近收最上层面板（速达内嵌网页 → AI 对话抽屉），无面板时主窗收进托盘 ----
// 弹窗/右键菜单/下拉都有自己的 ESC 关闭逻辑，命中它们时直接让行；其余情况
// ESC 一律收主窗（即使光标在输入框/编辑区，与「打开面板→ESC 收起」的预期一致）。
// 判定口径收在 utils/floatingSurface.ts 一份：新写的浮层在根元素加
// `data-floating-surface` 即自动纳入，不要再往这里加 class 名字
function onMainEscape(e: KeyboardEvent) {
  if (e.key !== 'Escape' || e.defaultPrevented || e.isComposing) return
  if (hasFloatingSurface()) return
  if (activeView.value === 'suda-web' && sudaWebPanel.value) {
    e.preventDefault()
    closeSudaWebPanel()
    return
  }
  if (chatOpen.value) {
    e.preventDefault()
    closeChatDrawer()
    return
  }
  if (!isTauri()) return
  e.preventDefault()
  // 与标题栏「最小化到托盘」同一条命令：走 Rust 侧显隐状态位，全局快捷键/悬浮球联动不错位
  void tauriApi.hideToTray().catch(() => {})
}

// 用 pointerdown 的捕获阶段拿「按下」事件，比 click 更早，避免和抽屉内部按钮的
// click 抢时序。判定：
//   1) 抽屉内部（输入框/会话菜单/拖拽改尺寸手柄等）→ 不算外部；
//   2) 标记了 data-chat-opener 的对话入口（标题栏对话按钮）→ 不算外部，
//      交给它自己的 click 去切换，否则「按下先收起、click 再打开」会互相抵消。
function onDocPointerDown(e: PointerEvent) {
  if (!chatOpen.value) return
  const t = e.target as HTMLElement | null
  if (!t || typeof t.closest !== 'function') return
  // 抽屉内部 + 对话入口按钮都不算外部；
  // 另外两个是 Teleport 到 body 的浮层（会话菜单 / 模型下拉），它们不在 .chat-dock 里，
  // 但属于对话面板的操作——不豁免的话 pointerdown 会先把抽屉收起，导致「新建/删除对话」点了没反应。
  if (
    t.closest('.chat-dock') ||
    t.closest('[data-chat-opener]') ||
    t.closest('.cp-menu') ||
    t.closest('.app-select-menu')
  ) return
  closeChatDrawer()
}

async function onOpenResource(r: Resource) {
  searchVisible.value = false
  try {
    await store.launchResource(r.id)
  } catch (e) {
    if (isTargetMissingError(e)) {
      showToast(`找不到「${r.name}」对应的应用（可能已卸载或移动），可在速达页删除该条目`)
      return
    }
    showToast(`无法启动「${r.name}」：${String(e)}`)
  }
}

async function onOpenNote(n: Note) {
  await revealSearchNote(n.id)
}

// ---- 轻提示 ----
interface ToastAction {
  label: string
  onClick: () => void
}

const toastMsg = ref('')
const toastAction = ref<ToastAction | null>(null)
let toastTimer: ReturnType<typeof setTimeout> | null = null

function showToast(msg: string, action?: ToastAction) {
  toastMsg.value = msg
  toastAction.value = action ?? null
  if (toastTimer) clearTimeout(toastTimer)
  toastTimer = setTimeout(() => {
    toastMsg.value = ''
    toastAction.value = null
  }, action ? 5000 : 2200)
}

provide('showToast', showToast)

</script>

<template>
  <div class="app-shell">
    <!-- 应用壁纸层：仅主窗口渲染，垫在全部内容之下、body 渐变之上（模糊作用于本层整体，见 ADR 0002） -->
    <div v-if="wallpaperSrc" class="wallpaper-layer" aria-hidden="true">
      <img
        class="wallpaper-img"
        :class="{ blur: store.state.config.wallpaper_blur && !store.state.config.wallpaper_immersive }"
        :src="wallpaperSrc"
        alt=""
        @error="onWallpaperError"
      />
      <!-- 壁纸蒙版：主题底色罩层，在壁纸鲜亮度与文字/图标对比度之间取平衡 -->
      <div class="wallpaper-veil" :style="{ opacity: wallpaperVeil }"></div>
      <div class="wallpaper-glow"></div>
    </div>
    <TitleBar
      :titlebar-defaults="titlebarDefaults"
      @search="toggleSearch"
      @chat="toggleChat"
    />

    <!-- 侧栏宽度由配置 sidebar_width 驱动（设置 → 外观可调，也可直接拖右侧手柄）：
         收起态恒 56px；展开态用内联变量覆盖 grid 列宽，不用改 CSS 常量 -->
    <div
      class="app-body"
      :class="{ collapsed: sidebarCollapsed, 'sb-resizing': sbResizing }"
      :style="{ '--sidebar-w': `${sidebarWidth}px` }"
    >
      <aside
        class="sidebar"
        :class="{ collapsed: sidebarCollapsed }"
        aria-label="应用侧栏"
      >
        <nav class="sidebar-nav" aria-label="主要导航">
          <button
            v-for="item in visibleNavigation"
            :key="item.id"
            class="sidebar-nav-item"
            :class="{ active: activeView === item.id }"
            :aria-current="activeView === item.id ? 'page' : undefined"
            :data-tip="item.label"
            type="button"
            @click="onNavClick(item.id)"
          >
            <span class="sidebar-nav-icon" aria-hidden="true">
              <component :is="item.icon" :size="16" :stroke-width="2" />
            </span>
            <span>{{ item.label }}</span>
          </button>
        </nav>

        <!-- 固定到侧栏的扩展：点击即在主区打开（view 形态）。方案 B+A：两态都内部滚动，
             收起态末尾另有「⋯更多」名称索引菜单（滚动逐个翻 / 菜单按名直达，见 openSbExtListMenu） -->
        <div v-if="sidebarExtensions.length" class="sidebar-ext">
          <p class="sidebar-ext-label">扩展</p>
          <!-- 滚动收敛到内层：外层要装（收起态的）⋯更多按钮，收起态它必须常显不被滚走 -->
          <div ref="extListEl" class="sidebar-ext-list" @scroll="hideSbTip">
            <button
              v-for="ext in sidebarExtensions"
              :key="ext.id"
              class="sidebar-nav-item"
              :data-ext-id="ext.id"
              :class="{ active: activeView === 'extension' && openedExtension?.id === ext.id }"
              :aria-current="activeView === 'extension' && openedExtension?.id === ext.id ? 'page' : undefined"
              :data-tip="ext.name"
              type="button"
              @click="openSidebarExtension(ext); hideSbTip()"
              @mouseenter="showSbTip(ext.name, $event)"
              @mouseleave="hideSbTip"
              @contextmenu="onSidebarExtContextMenu(ext, $event)"
            >
              <span class="sidebar-nav-icon" :class="{ 'has-img': !!ext.icon }" aria-hidden="true">
                <img
                  v-if="ext.icon"
                  class="sidebar-ext-img"
                  :src="iconSrc(ext.icon)"
                  :alt="ext.name"
                  draggable="false"
                />
                <Puzzle v-else :size="15" :stroke-width="2" />
              </span>
              <span>{{ ext.name }}</span>
              <!-- 常驻标识绿点：贴图标正下方（状态灯，读在跑实例而非配置——
                   结束本次常驻后熄灭，下次打开再亮）。用 <i> 不用 <span>——收起态与窄屏的
                   隐藏文字规则按 span 选择器收网，span 绿点会被一并隐藏；图标容器在收起态
                   overflow:hidden 会裁掉出圆的下半截，所以挂在导航项上而非图标内 -->
              <i v-if="keepAliveMounted.includes(ext.id)" class="sidebar-ext-ka-dot" title="常驻后台运行中" aria-hidden="true"></i>
            </button>
          </div>
          <!-- ⋯更多：全部固定扩展的名称索引菜单。仅收起态且图标列实测溢出时才出现
               （高度够不显示三点，见 measureExtOverflow）；气泡与本组一致走 JS 浮层 -->
          <button
            v-if="sidebarCollapsed && collapsedExtOverflow"
            class="sidebar-ext-more"
            type="button"
            data-tip="固定扩展"
            aria-label="全部固定扩展"
            @click="openSbExtListMenu($event)"
            @mouseenter="showSbTip('固定扩展', $event)"
            @mouseleave="hideSbTip"
          >
            <MoreHorizontal :size="15" :stroke-width="2" aria-hidden="true" />
          </button>
        </div>

        <div class="sidebar-foot">
        <button
          class="sidebar-status"
          :class="{ active: activeView === 'extensions' }"
          type="button"
          aria-label="打开扩展中心"
          data-tip="扩展中心"
          @click="activeView = 'extensions'"
        >
          <Puzzle :size="15" :stroke-width="2" aria-hidden="true" />
          <span>扩展中心</span>
        </button>

        <button
          class="sidebar-status"
          :class="{ active: activeView === 'settings' }"
          type="button"
          aria-label="打开设置"
          data-tip="设置"
          @click="activeView = 'settings'"
        >
          <Settings :size="15" :stroke-width="2" aria-hidden="true" />
          <span>设置</span>
        </button>
        <button
          v-if="store.state.config.sidebar_toggle"
          class="sidebar-status sidebar-collapse"
          type="button"
          :aria-label="sidebarCollapsed ? '展开侧边栏' : '收起侧边栏'"
          :data-tip="sidebarCollapsed ? '展开侧边栏' : '收起侧边栏'"
          @click="toggleSidebar"
        >
          <component
            :is="sidebarCollapsed ? ChevronRight : ChevronLeft"
            :size="15"
            :stroke-width="2"
            aria-hidden="true"
          />
          <span v-if="!sidebarCollapsed">收起</span>
        </button>
        </div>
      </aside>

      <!-- 侧栏右缘拖拽调宽手柄（展开态才渲染）：拖拽期只改本地草稿，松手落一次盘。
           放 grid 里会让列宽计算变复杂，故绝对定位骑在列边界上 -->
      <button
        v-if="!sidebarCollapsed"
        type="button"
        class="sb-resizer"
        aria-label="拖动调整侧栏宽度"
        title="拖动调整侧栏宽度（也可在设置 → 外观里调）"
        @pointerdown="onSbResizeStart"
      ></button>

      <!-- 收起态扩展组 hover 名称气泡：fixed 定位浮层（扩展组是滚动容器，::after 会被裁，见 showSbTip） -->
      <div v-if="sbTip" class="sb-ext-tip" :style="{ left: sbTip.x + 'px', top: sbTip.y + 'px' }">{{ sbTip.text }}</div>

      <div class="main-area">
        <main class="workspace" aria-label="主工作区">
        <!-- 工作台：可自定义布局（12 列单元格网格，模块库编辑器） -->
        <div
          v-if="activeView === 'dashboard'"
          class="dash-wrap"
          @contextmenu="openDashboardContextMenu"
        >
          <div
            v-if="layout.placements.value.length"
            class="dash-grid"
            :style="{
              gridTemplateRows: `repeat(${dashGridRows}, minmax(var(--dash-row-min), 1fr))`,
              '--dash-rows': dashGridRows,
            }"
          >
            <div
              v-for="p in layout.placements.value"
              :key="p.id"
              class="dash-cell"
              :style="dashCellStyle(p)"
            >
              <component
                :is="dashCardComponent(p.id)"
                v-bind="dashCardProps(p)"
                @go-suda="activeView = 'suda'"
              />
            </div>
          </div>
          <div v-else class="dash-empty">
            <p>工作台还没有模块，右键空白处或去设置里自定义布局吧</p>
            <button class="pill-btn" type="button" @click="openLayoutEditor">自定义布局</button>
          </div>
        </div>

        <!-- 待办视图：标签筛选 / 月·周日历 / 周期待办（宽窗左右同屏，窄窗单栏） -->
        <TodoView v-else-if="activeView === 'todos'" />

        <!-- 速记：三栏视图（文件夹树 / 列表 / 编辑器，docs/speednote-plan.md） -->
        <SpeednoteView v-else-if="activeView === 'notes'" ref="speednoteRef" class="view view-notes" />

        <!-- 知识库：资料库 / 文档详情 / 添加资料（问答统一在 AI 助手） -->
        <KnowledgeBaseView
          v-else-if="activeView === 'kb'"
          ref="kbViewRef"
          class="view view-kb"
          :open-request="kbOpenRequest"
          @ask="onKbAsk"
        />

        <!-- 速达：独立视图 -->
        <section v-else-if="activeView === 'suda'" class="view view-suda" tabindex="-1" aria-label="速达">
          <Suda />
        </section>

        <!-- 速达网页内嵌面板（ADR 0011）：工具栏是 DOM，内容区是预创建子 webview 的空白位 -->
        <section
          v-else-if="activeView === 'suda-web'"
          class="view view-suda-web"
          tabindex="-1"
          aria-label="应用内浏览器"
        >
          <SudaWebPanel
            v-if="sudaWebPanel"
            :resource-id="sudaWebPanel.id"
            :url="sudaWebPanel.url"
            :name="sudaWebPanel.name"
            @close="closeSudaWebPanel"
          />
        </section>

        <!-- 扩展中心：独立视图 -->
        <section v-else-if="activeView === 'extensions'" class="view view-extensions" tabindex="-1" aria-label="扩展中心">
          <ExtensionCenter
            :jump-settings="extensionSettingsJump"
            @open="onOpenExtension"
            @open-surface="(ext, surface) => openExtensionSurface(ext.id, surface)"
            @changed="onExtensionsChanged"
            @open-skills="onOpenSkillsSettings"
          />
        </section>

        <!-- 扩展运行视图：主区渲染扩展入口（iframe + window.xhub 桥 API）。
             不带宿主工具栏：扩展名与「窗口/抽屉」多形态打开入口已由扩展中心承载。
             常驻扩展由下方停车场层显示（iframe 不能挪窝），这里只渲染非常驻实例 -->
        <section v-else-if="activeView === 'extension'" class="view view-extension" tabindex="-1" aria-label="扩展">
          <ExtensionView
            v-if="openedExtension && !isExtKeepAlive(openedExtension.id)"
            :ext-id="openedExtension.id"
            :surface="openedExtension.surface"
            :reload-key="extensionReloadTick"
            @close="closeExtension"
          />
        </section>

        <!-- AI 助手视图见下方 chat-layer：ChatPanel 常驻单实例，view 形态只是同一容器换布局（约定 33） -->

        <!-- 设置：独立视图 -->
        <section v-else-if="activeView === 'settings'" class="view view-settings" tabindex="-1" aria-label="设置">
          <SettingsView
            :key="settingsMenuNonce"
            :initial-section="settingsSection"
            @open-layout-editor="openLayoutEditor"
            @open-extensions="onOpenExtensionsView"
          />
        </section>

        <!-- 自定义布局编辑器：独立视图（从设置进入，完成后回主页面）。
             这里必须写显式 v-else-if、不能留裸 v-else 兜底——activeView === 'chat' 的画面
             由下方常驻 chat-layer 渲染（约定 33），兜底分支会把 chat 错捕成布局编辑器，
             表现为「AI 助手视图透出整块编辑器画布」（2026-10-31 踩过） -->
        <section
          v-else-if="activeView === 'layout-editor'"
          class="view view-layout-editor"
          tabindex="-1"
          aria-label="自定义布局"
        >
          <DashboardLayoutEditor @done="activeView = 'dashboard'" />
        </section>
        </main>

        <!-- 扩展常驻停车场：常驻扩展的 view 实例永居此层（iframe 挪窝必重载，不能搬进搬出），
             v-show 切换显示——切走页面层隐藏、实例继续跑。z-index 低于聊天抽屉(40)/扩展抽屉(45)，
             抽屉照常悬浮在常驻扩展之上 -->
        <div
          v-show="activeView === 'extension' && !!openedExtension && keepAliveMounted.includes(openedExtension.id)"
          class="ext-keepalive-layer"
        >
          <div
            v-for="id in keepAliveMounted"
            :key="id"
            v-show="openedExtension?.id === id"
            class="ekal-item"
          >
            <ExtensionView
              :ext-id="id"
              surface="view"
              :reload-key="keepAliveReloadTicks[id] ?? 0"
              @close="closeExtension"
            />
          </div>
        </div>

        <!-- AI 对话常驻层（约定 33）：同一个 ChatPanel 实例的两种形态——
             dock = 覆盖式抽屉悬浮在内容上方（可从上下左右滑入，尺寸可拖拽）；
             view = 「AI 助手」视图，占满主区（左会话列表 + 右会话框）。
             首次使用才挂载（异步分包），之后只做 v-show 显隐，流式期间收抽屉/切视图不中断 -->
        <Transition :name="chatDockTransition" @after-leave="onChatDockAfterLeave">
          <div
            v-if="chatPanelAlive"
            v-show="chatOpen || activeView === 'chat'"
            class="chat-dock"
            :class="chatViewVisual ? 'layer-view' : `dock-${chatSide}`"
            :style="chatViewVisual ? undefined : {
              opacity: store.state.config.chat_panel_opacity ?? 1,
              ...chatDockStyle,
            }"
          >
            <ChatSessionSidebar
              v-show="chatViewVisual"
              :panel="chatPanelRef"
            />
            <ChatPanel
              ref="chatPanelRef"
              :side="chatSide"
              :mode="chatViewVisual ? 'view' : 'dock'"
              @toggle="onChatToggle"
              @open-model-settings="onOpenChatSettings"
              @open-account-settings="onOpenAccountSettings"
              @open-kb-citation="onKbCitation"
              @resized="onChatPanelResized"
            />
          </div>
        </Transition>

        <!-- 扩展抽屉（覆盖式，右侧滑出） -->
        <Transition name="chat-drawer">
          <div v-if="drawerExtension" class="ext-drawer">
            <div class="ext-drawer-header">
              <span class="ext-drawer-title">{{ drawerExtension.name }}</span>
              <button
                class="ext-drawer-close"
                type="button"
                aria-label="关闭抽屉"
                @click="closeExtensionDrawer"
              >
                <ChevronRight :size="16" :stroke-width="2" aria-hidden="true" />
              </button>
            </div>
            <div class="ext-drawer-body">
              <ExtensionView
                :ext-id="drawerExtension.id"
                :surface="drawerExtension.surface"
                :reload-key="extensionReloadTick"
              />
            </div>
          </div>
        </Transition>
      </div>
    </div>

    <GlobalSearch
      :visible="searchVisible"
      :extensions="installedExtensions"
      @close="searchVisible = false"
      @open-resource="onOpenResource"
      @open-note="onOpenNote"
      @open-todo="onOpenTodo"
      @open-settings="onOpenSettings"
      @open-extension="onOpenSearchExtension"
    />
    <!-- 侧栏固定扩展右键菜单：常驻实例的 重载 / 关闭（紧凑宽度，贴两字项内容） -->
    <ContextMenu
      :visible="sidebarExtMenu !== null"
      :x="sidebarExtMenu?.x ?? 0"
      :y="sidebarExtMenu?.y ?? 0"
      :items="sidebarExtMenuItems"
      compact
      @close="sidebarExtMenu = null"
    />
    <!-- ⋯更多菜单：全部固定扩展的名称索引（收起态左键打开，A+B 混合，见 openSbExtListMenu） -->
    <ContextMenu
      :visible="sbExtListMenu !== null"
      :x="sbExtListMenu?.x ?? 0"
      :y="sbExtListMenu?.y ?? 0"
      :items="sbExtListMenuItems"
      @close="sbExtListMenu = null"
    />
    <PromptManageDialog
      :visible="promptManageVisible"
      @close="promptManageVisible = false"
    />
    <SudaCustomEditDialog
      v-if="sudaCustomEditId"
      :slot-id="sudaCustomEditId"
      :visible="!!sudaCustomEditId"
      @close="sudaCustomEditId = null"
    />
    <ContextMenu
      :visible="dashboardContextMenu.visible"
      :x="dashboardContextMenu.x"
      :y="dashboardContextMenu.y"
      :items="dashboardContextMenu.items"
      @close="dashboardContextMenu.visible = false"
    />

    <Transition name="toast">
      <div v-if="toastMsg" class="toast">
        <span class="toast-msg" :title="toastMsg">{{ toastMsg }}</span>
        <button
          v-if="toastAction"
          class="toast-action"
          type="button"
          @click="toastAction.onClick()"
        >
          {{ toastAction.label }}
        </button>
      </div>
    </Transition>
  </div>
</template>

<style scoped>
/* 应用壁纸层：z-index -1 加入根层叠上下文负相位，盖过 body 渐变、垫在全部内容之下 */
.wallpaper-layer {
  position: fixed;
  inset: 0;
  z-index: -1;
  overflow: hidden;
  pointer-events: none;
}
.wallpaper-img {
  width: 100%;
  height: 100%;
  object-fit: cover;
  object-position: center;
}
.wallpaper-img.blur {
  filter: blur(8px);
  /* 收进模糊产生的四周透明羽化 */
  transform: scale(1.06);
}
/* 壁纸蒙版：取主题中性底色（亮色近白/暗色近黑，随模式联动），文字对比度兜底 */
.wallpaper-veil {
  position: absolute;
  inset: 0;
  background: linear-gradient(150deg, var(--bg-base-a) 0%, var(--bg-base-b) 100%);
}
/* 主题光晕叠加：壁纸替换渐变背景但保留主题氛围（--glow-* 随模式/预设联动） */
.wallpaper-glow {
  position: absolute;
  inset: 0;
  background:
    radial-gradient(1200px 800px at 12% -8%, var(--glow-a), transparent 55%),
    radial-gradient(1000px 700px at 100% 4%, var(--glow-b), transparent 55%),
    radial-gradient(1200px 900px at 55% 118%, var(--glow-c), transparent 55%);
}

.app-shell {
  min-height: 100dvh;
  height: 100%;
  display: flex;
  flex-direction: column;
  background: transparent;
  overflow: hidden;
  position: relative;
}

.app-body {
  flex: 1;
  min-height: 0;
  display: grid;
  /* 展开态宽度来自配置 --sidebar-w（默认 220，设置 → 外观可调 / 拖手柄调整）；
     变量缺省时回落 220px，保证任何宿主下都不塌 */
  grid-template-columns: var(--sidebar-w, 220px) minmax(0, 1fr);
  transition: grid-template-columns 0.18s ease-out;
  position: relative;
}
.app-body.collapsed {
  grid-template-columns: 56px minmax(0, 1fr);
}
/* 拖拽调宽期间禁掉过渡：0.18s 缓动会让指针跟手出现滞后感 */
.app-body.sb-resizing {
  transition: none;
}
/* 侧栏右缘拖拽手柄：4px 命中区骑在列边界上，hover/拖拽时显一条品牌色细线 */
.sb-resizer {
  position: absolute;
  top: 0;
  bottom: 0;
  left: calc(var(--sidebar-w, 220px) - 2px);
  width: 4px;
  cursor: col-resize;
  z-index: 6;
  background: transparent;
  border: none;
  padding: 0;
  transition: background 0.15s;
}
.sb-resizer:hover,
.app-body.sb-resizing .sb-resizer {
  background: color-mix(in srgb, var(--brand-500) 45%, transparent);
}
/* 收起态没有拖拽意义（宽度恒 56），手柄不渲染 */
.sidebar {
  min-width: 0;
  min-height: 0;
  display: flex;
  flex-direction: column;
  gap: var(--space-4);
  /* 顶部贴齐标题栏下沿，菜单与内容卡片头部对齐 */
  padding: 0 var(--space-3) var(--space-3);
  background: transparent;
  overflow: hidden;
  transition: padding 0.18s ease-out;
}
.sidebar.collapsed {
  padding: 0 8px var(--space-3);
}
/* 铬件（侧栏）始终全透明：与背景（渐变/壁纸）构成同一个连续平面，表面只属于卡片（ADR 0003） */
/* 侧栏 hover 气泡是瞬态表面（实底 + 自带 blur），不吃壁纸态的文字光晕 */
html[data-wallpaper='1'] .sidebar [data-tip]::after,
html[data-wallpaper='1'] .title-bar [data-tip]::after {
  text-shadow: none;
}
.sidebar-nav {
  display: flex;
  flex-direction: column;
  gap: var(--space-1);
  /* 方案 B：主导航不参与挤压——扩展组是唯一弹性区（overflow 由 .sidebar-ext 负责） */
  flex-shrink: 0;
}
.sidebar-nav-item {
  position: relative;
  display: flex;
  align-items: center;
  gap: var(--space-2);
  min-height: 36px;
  padding: 0 var(--space-2);
  border: 0;
  border-radius: var(--radius-sm);
  background: transparent;
  color: var(--text-2);
  font-size: 0.8125rem;
  font-weight: 600;
  text-align: left;
  cursor: pointer;
  transition: background 150ms ease-out, color 150ms ease-out;
}
.sidebar-nav-item:hover,
.sidebar-nav-item.active {
  background: var(--brand-50);
  color: var(--brand-500);
}
.sidebar-nav-item.active {
  font-weight: 700;
}
.sidebar-nav-icon {
  width: 24px;
  height: 24px;
  flex-shrink: 0;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  border-radius: 50%;
  transition: background 150ms ease-out, color 150ms ease-out, box-shadow 150ms ease-out;
}
.sidebar-status {
  display: flex;
  align-items: center;
  gap: var(--space-2);
  min-height: 34px;
  padding: 0 var(--space-2);
  background: transparent;
  color: var(--text-3);
  font-size: 0.75rem;
  text-align: left;
  border: 0;
  cursor: pointer;
}
.sidebar-nav + .sidebar-status { margin-top: auto; }
.sidebar-foot {
  margin-top: auto;
  display: flex;
  flex-direction: column;
  gap: var(--space-4);
  /* 方案 B：底部入口（扩展中心/设置/收起）同样锁死不压缩，绝不被挤出可视区 */
  flex-shrink: 0;
}
/* 固定到侧栏的扩展组：独立区块，与主导航视觉一致；滚动收敛到内层 .sidebar-ext-list，
   外层只负责 标签 + 列表 + （收起态）⋯更多 的纵向排布 */
.sidebar-ext {
  display: flex;
  flex-direction: column;
  gap: var(--space-1);
  min-height: 0;
}
.sidebar-ext-list {
  display: flex;
  flex-direction: column;
  gap: var(--space-1);
  min-height: 0;
  /* 唯一弹性滚动区：空间不足时收缩出滚动条，不挤占主导航/底栏（两态同此规则） */
  flex: 0 1 auto;
  overflow-y: auto;
}
/* 收起态 ⋯更多：全部固定扩展的名称索引菜单入口（滚动逐个翻之外的一跳直达），
   40×40 圆与收起态导航项同几何；fixed 菜单/浮层都不在滚动容器里，不会被裁 */
.sidebar-ext-more {
  display: flex;
  align-items: center;
  justify-content: center;
  width: 40px;
  min-height: 40px;
  flex-shrink: 0;
  padding: 0;
  border: 0;
  border-radius: 50%;
  background: transparent;
  color: var(--text-3);
  cursor: pointer;
  transition: background 150ms ease-out, color 150ms ease-out;
}
.sidebar-ext-more:hover {
  background: color-mix(in srgb, var(--brand-500) 8%, transparent);
  color: var(--brand-500);
}
.sidebar-ext-label {
  margin: 0;
  padding: 0 var(--space-2);
  font-size: 0.6875rem;
  font-weight: 700;
  letter-spacing: 0.04em;
  text-transform: uppercase;
  color: var(--text-3);
}
/* 扩展图标：无图回退（Puzzle）才用中性软底 + 细描边；有图时不加任何托底，按图片原样显示 */
.sidebar-ext .sidebar-nav-icon {
  background: var(--bg-card-soft);
  box-shadow: inset 0 0 0 1px var(--border-soft);
}
.sidebar-ext .sidebar-nav-icon.has-img {
  background: transparent;
  box-shadow: none;
}
.sidebar-ext-img {
  width: 100%;
  height: 100%;
  object-fit: contain;
  padding: 4px;
}
/* 常驻扩展绿点：贴图标正下方作状态灯，与图标留 2px 间隙不黏连。
   展开态导航项 36px 高、图标 24px 左起 8px 内边距（图标水平中心 x=20、下缘 y=30），
   下移 2px 出项界（.sidebar-ext 纵向不裁切，仅整组边界才裁）；收起态导航项 40×40 圆、
   图标居中（下缘 y=32），走下方覆盖规则 */
.sidebar-ext-ka-dot {
  position: absolute;
  left: 20px;
  bottom: -2px;
  width: 6px;
  height: 6px;
  border-radius: 999px;
  background: var(--c-green);
}
.sidebar.collapsed .sidebar-ext-ka-dot {
  left: 50%;
  transform: translateX(-50%);
  bottom: 0;
}
.sidebar.collapsed .sidebar-ext {
  align-items: center;
  gap: 6px;
  /* 方案 B+A：列表内层滚动 + ⋯更多常显；外层不滚，浮层/菜单（均 fixed）不受影响 */
}
.sidebar.collapsed .sidebar-ext-list {
  align-items: center;
  gap: 6px;
  overflow-y: auto;
}
/* 滚动容器会裁掉 ::after 气泡（历史坑）：本组禁用，hover 走 JS 浮层（.sb-ext-tip） */
.sidebar.collapsed .sidebar-ext [data-tip]::after { display: none; }
/* 收起态细条不显示滚动条：56px 侧栏扣掉内边距只剩 ~40px，经典滚动条占布局宽度，
   会把 40px 圆图标挤出视口甚至诱发横向滚动条。滚轮仍可滚（overflow-y:auto 保留），
   可发现性与按名直达交给「⋯更多」菜单 */
.sidebar.collapsed .sidebar-ext-list {
  overflow-x: hidden;
  scrollbar-width: none;
}
.sidebar.collapsed .sidebar-ext-list::-webkit-scrollbar { display: none; }
.sidebar.collapsed .sidebar-ext-label {
  display: none;
}
.sidebar.collapsed .sidebar-ext .sidebar-nav-icon {
  overflow: hidden;
}
.sidebar-status:hover { color: var(--text-1); }
.sidebar-status.active {
  background: var(--brand-50);
  color: var(--brand-500);
}

/* 收起态：只保留图标 */
.sidebar.collapsed .sidebar-nav-item,
.sidebar.collapsed .sidebar-status {
  justify-content: center;
  padding: 0;
}
.sidebar.collapsed .sidebar-nav-item {
  width: 40px;
  min-height: 40px;
  border-radius: 50%;
}
.sidebar.collapsed .sidebar-nav-item:hover {
  background: color-mix(in srgb, var(--brand-500) 8%, transparent);
}
.sidebar.collapsed .sidebar-nav-item.active,
.sidebar.collapsed .sidebar-nav-item.active:hover {
  background: color-mix(in srgb, var(--brand-500) 10%, transparent);
}
.sidebar.collapsed .sidebar-nav-item.active .sidebar-nav-icon {
  background: color-mix(in srgb, var(--brand-500) 10%, transparent);
  box-shadow: inset 0 0 0 1px color-mix(in srgb, var(--brand-500) 10%, transparent);
}
.sidebar.collapsed .sidebar-nav-item > span:not(.sidebar-nav-icon),
.sidebar.collapsed .sidebar-status span {
  display: none;
}
.sidebar.collapsed .sidebar-status {
  min-height: 34px;
}
.sidebar.collapsed .sidebar-nav {
  align-items: center;
  gap: 6px;
}

/* 收起态：hover 图标时在右侧显示名称气泡 */
.sidebar.collapsed {
  overflow: visible;
}
.sidebar.collapsed .sidebar-status {
  position: relative;
}
.sidebar.collapsed [data-tip]::after {
  content: attr(data-tip);
  position: absolute;
  left: calc(100% + 12px);
  top: 50%;
  transform: translateY(-50%);
  padding: 4px 10px;
  font-size: 0.75rem;
  font-weight: 500;
  white-space: nowrap;
  color: var(--text-1);
  background: var(--bg-card-solid);
  border: 1px solid var(--border-soft);
  border-radius: var(--radius-sm);
  box-shadow: var(--shadow-card);
  backdrop-filter: blur(12px);
  -webkit-backdrop-filter: blur(12px);
  opacity: 0;
  pointer-events: none;
  transition: opacity 0.12s ease-out;
  z-index: 60;
}
.sidebar.collapsed [data-tip]:hover::after {
  opacity: 1;
  transition-delay: 0.3s;
}
/* 收起态扩展组的名称气泡走 JS 浮层（.sb-ext-tip，见 showSbTip）：扩展组方案 B 后是
   滚动容器，::after 会被裁剪，故禁用本组 CSS 气泡、由浮层给出同观感气泡 */
.sb-ext-tip {
  position: fixed;
  z-index: 60;
  transform: translateY(-50%);
  padding: 4px 10px;
  font-size: 0.75rem;
  font-weight: 500;
  white-space: nowrap;
  color: var(--text-1);
  background: var(--bg-card-solid);
  border: 1px solid var(--border-soft);
  border-radius: var(--radius-sm);
  box-shadow: var(--shadow-card);
  backdrop-filter: blur(12px);
  -webkit-backdrop-filter: blur(12px);
  pointer-events: none;
}

/* 主工作区：抽屉悬浮在内容上方，不再挤压左侧内容 */
.main-area {
  position: relative;
  min-width: 0;
  min-height: 0;
  display: flex;
  align-items: stretch;
  overflow: hidden;
}
.main-area .workspace {
  flex: 1;
  min-width: 0;
}

/* 覆盖式抽屉：absolute 悬浮于工作区之上，支持上下左右四个方位滑入 */
.main-area .chat-dock {
  position: absolute;
  z-index: 40;
  pointer-events: none;
}
.main-area .chat-dock :deep(.chat-panel) {
  height: 100%;
  width: 100%;
  pointer-events: auto;
}
.main-area .chat-dock.dock-right {
  top: 0;
  right: 0;
  bottom: 0;
}
.main-area .chat-dock.dock-left {
  top: 0;
  left: 0;
  bottom: 0;
}
.main-area .chat-dock.dock-top {
  top: 0;
  left: 0;
  right: 0;
}
.main-area .chat-dock.dock-bottom {
  bottom: 0;
  left: 0;
  right: 0;
}

/* view 形态（「AI 助手」视图）：同一常驻容器换布局——占满主区，左会话列表 + 右面板。
   定位/尺寸交给 inset+flex，不再吃 dock 的宽高内联样式与透明度设置 */
.main-area .chat-dock.layer-view {
  inset: 0;
  display: flex;
  gap: 10px;
}
.main-area .chat-dock.layer-view :deep(.chat-panel) {
  flex: 1;
  width: auto;
  min-width: 0;
}
/* 左栏与容器同享 pointer-events（容器本身 none，面板内已 auto） */
.main-area .chat-dock.layer-view :deep(.cv-side) {
  pointer-events: auto;
}

/* view 形态的显隐过渡：全屏面板不用抽屉的方位滑入，淡入淡出 */
.chat-layer-fade-enter-active,
.chat-layer-fade-leave-active {
  transition: opacity 0.18s ease-out;
}
.chat-layer-fade-enter-from,
.chat-layer-fade-leave-to {
  opacity: 0;
}

/* 四个方位的滑入/滑出过渡（配合 ChatPanel 内部尺寸拖拽，动画只做 transform） */
.chat-drawer-right-enter-active,
.chat-drawer-right-leave-active,
.chat-drawer-left-enter-active,
.chat-drawer-left-leave-active,
.chat-drawer-top-enter-active,
.chat-drawer-top-leave-active,
.chat-drawer-bottom-enter-active,
.chat-drawer-bottom-leave-active {
  transition: transform 0.24s ease-out, opacity 0.18s ease-out;
}
.chat-drawer-right-enter-from,
.chat-drawer-right-leave-to {
  transform: translateX(100%);
}
.chat-drawer-left-enter-from,
.chat-drawer-left-leave-to {
  transform: translateX(-100%);
}
.chat-drawer-top-enter-from,
.chat-drawer-top-leave-to {
  transform: translateY(-100%);
}
.chat-drawer-bottom-enter-from,
.chat-drawer-bottom-leave-to {
  transform: translateY(100%);
}

/* 工作台布局：12 列 fr 比例网格 + 行高 1fr 均分填满（缩放/分辨率只改每格像素值，布局结构不变）。
   行高带下限（--dash-row-min）：窗口够高时仍是 1fr 撑满、不滚动、不留白；窗口过矮时不再把每格
   压到几十像素后裁掉卡片内容，而是让 .dash-wrap 出现纵向滚动条兜底。 */
.dash-wrap {
  position: relative;
  height: 100%;
  min-height: 0;
  overflow-y: auto;
  overflow-x: hidden;
}
.dash-grid {
  display: grid;
  grid-template-columns: repeat(12, minmax(0, 1fr));
  gap: var(--space-4);
  padding: 0 20px 20px 0;
  height: 100%;
  --dash-row-min: 36px;
  min-height: calc(var(--dash-row-min) * var(--dash-rows) + var(--space-4) * (var(--dash-rows) - 1) + 20px);
}
.dash-cell {
  min-width: 0;
  min-height: 0;
  position: relative;
  display: flex;
  flex-direction: column;
  overflow: hidden;
  /* 容器查询容器：卡片内 cq 单位随格子缩放（形态化卡片的核心前提） */
  container-type: size;
}
.dash-cell > * {
  flex: 1;
  min-height: 0;
}
.dash-empty {
  height: 100%;
  min-height: 240px;
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: 12px;
  color: var(--text-3);
  font-size: 0.8125rem;
}

/* 独立视图 */
.view {
  height: 100%;
  min-height: 0;
  display: flex;
  flex-direction: column;
  overflow: hidden;
}

/* 速记视图：两栏布局（仅右下外边距，左上贴边与原版一致） */
.view-notes {
  padding: 0 20px 20px 0;
}
.view-suda {
  padding: 0 20px 20px 0;
}
.view-settings {
  padding: 0 20px 20px 0;
}
/* 扩展中心：覆盖组件内四边 padding，仅保留右下外边距（左上贴边与原版一致） */
.view-extensions :deep(.extension-center) {
  padding: 0 20px 20px 0;
}
/* 扩展运行视图（整页形态既定标准）：宿主零边距，留白由扩展页自行控制——
   默认左上 0 / 右下 20（skill 模板内置），用户选「完全无边距」的扩展四面贴边 */
.view-extension {
  padding: 0;
}

/* 扩展常驻停车场：绝对定位盖住工作区（iframe 永居此层，v-show 切换显示）。
   z-index 低于聊天抽屉(40)/扩展抽屉(45)，两个抽屉照常悬浮在常驻扩展之上 */
.ext-keepalive-layer {
  position: absolute;
  inset: 0;
  z-index: 30;
}
.ekal-item {
  position: absolute;
  inset: 0;
}
/* 常驻实例的宿主快捷操作已移至侧栏固定扩展的右键菜单（视图右上角是扩展自己的
   按钮区，宿主按钮叠上去会误触） */

/* 扩展抽屉：absolute 悬浮于工作区之上，右侧滑入 */
.ext-drawer {
  position: absolute;
  top: 0;
  right: 0;
  bottom: 0;
  z-index: 45;
  width: 480px;
  max-width: 82vw;
  display: flex;
  flex-direction: column;
  background: var(--bg-card-solid);
  border-left: 1px solid var(--border-strong);
  box-shadow: var(--shadow-dock);
  pointer-events: auto;
}
/* 壁纸态：抽屉是瞬态表面，改用真实取景模糊 + 玻璃底 ——
   否则那块 0.88 的不透明白会把壁纸切成一块死白（它不在 main 子树里，
   拿不到透底态对 --bg-card-solid 的覆盖，取的是 root 的 0.88 白）。 */
html[data-wallpaper='1'] .ext-drawer {
  background: var(--frost-surface);
  backdrop-filter: blur(18px) saturate(1.15);
  border-left-color: var(--border-soft);
}
/* 真实透底（玻璃透明度 < 0.9 或沉浸模式）：去掉白描边只留中性落影，文字加一档光晕（口径同 .card） */
html[data-wallpaper-clear='1'] .ext-drawer {
  border-left-color: transparent;
  box-shadow: -8px 0 30px rgba(0, 0, 0, 0.2);
  text-shadow: 0 1px 2px rgba(255, 255, 255, 0.5), 0 0 4px rgba(255, 255, 255, 0.3);
}
html[data-theme='dark'][data-wallpaper-clear='1'] .ext-drawer {
  text-shadow: 0 1px 2px rgba(0, 0, 0, 0.5), 0 0 4px rgba(0, 0, 0, 0.3);
}
.ext-drawer-header {
  flex-shrink: 0;
  display: flex;
  align-items: center;
  justify-content: space-between;
  padding: 10px 14px;
  border-bottom: 1px solid var(--border-soft);
}
.ext-drawer-title {
  font-size: 0.875rem;
  font-weight: 650;
  color: var(--text-1);
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}
.ext-drawer-close {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 28px;
  height: 28px;
  border: 0;
  border-radius: var(--radius-sm);
  background: transparent;
  color: var(--text-3);
  cursor: pointer;
  transition: background 0.15s, color 0.15s;
}
.ext-drawer-close:hover {
  background: var(--brand-50);
  color: var(--brand-500);
}
.ext-drawer-body {
  flex: 1;
  min-height: 0;
  display: flex;
}
.ext-drawer-body :deep(.extension-view) {
  flex: 1;
  min-width: 0;
  min-height: 0;
}
.view-layout-editor {
  padding: 0 20px 20px 0;
}

@media (max-width: 1100px) {
  .workspace { padding: 0 10px 10px 0; }
  /* 窄窗口下视图外边距交给 workspace，避免叠加 */
  .dash-grid { padding: 0; }
  .view-notes { padding: 0; }
  .view-suda { padding: 0; }
  .view-settings { padding: 0; }
}

/* 窄窗口：保持 6 列（拖拽坐标与压缩算法固定按 6 列计算），仅收窄外边距 */
@media (max-width: 720px) {
  .app-body { grid-template-columns: 1fr; }
  .app-body.collapsed { grid-template-columns: 1fr; }
  .sidebar { position: relative; max-height: 280px; }
  .sidebar.collapsed { padding: 0 var(--space-3) var(--space-3); }
  .sidebar.collapsed .sidebar-nav-item,
  .sidebar.collapsed .sidebar-status {
    justify-content: flex-start;
    padding: 0 var(--space-3);
  }
  .sidebar.collapsed .sidebar-nav-item span,
  .sidebar.collapsed .sidebar-status span {
    display: initial;
  }
  /* 窄屏收起态：内边距回到 12px（图标水平中心 x=24），绿点跟图标而非整项居中 */
  .sidebar.collapsed .sidebar-ext-ka-dot {
    left: 24px;
    transform: none;
  }
  .workspace { padding: 0 var(--space-2) var(--space-2) 0; overflow-y: auto; }
}

/* 轻提示 */
.toast {
  position: fixed;
  top: 56px;
  left: 50%;
  transform: translateX(-50%);
  z-index: 500;
  display: flex;
  align-items: center;
  gap: 12px;
  background: var(--text-1);
  color: var(--text-on-accent);
  font-size: 0.8125rem;
  font-weight: 500;
  padding: 9px 18px;
  border-radius: var(--radius-pill);
  box-shadow: var(--shadow-dock);
  max-width: 70vw;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
  pointer-events: auto;
}
.toast-msg {
  overflow: hidden;
  text-overflow: ellipsis;
}
.toast-action {
  flex-shrink: 0;
  border: none;
  background: color-mix(in srgb, var(--text-on-accent) 10%, transparent);
  color: inherit;
  font-size: 0.75rem;
  font-weight: 700;
  padding: 3px 10px;
  border-radius: var(--radius-pill);
  cursor: pointer;
  transition: background 0.15s;
}
.toast-action:hover {
  background: color-mix(in srgb, var(--text-on-accent) 14%, transparent);
}
.toast-enter-active,
.toast-leave-active {
  transition: opacity 0.2s ease-out, transform 0.2s ease-out;
}
.toast-enter-from,
.toast-leave-to {
  opacity: 0;
  transform: translateX(-50%) translateY(-8px);
}
</style>
