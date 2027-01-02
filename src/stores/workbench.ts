import { reactive, readonly } from 'vue'
import { normalizeNoteEditorMode } from '../utils/noteEditorMode'
import { needsFullNoteFetch } from '../utils/noteRefresh'
import { compareByOrder, groupOf } from '../utils/todoSchedule'
import { isHttpWebTarget } from '../utils/web'
import { buildRecentManualOrder } from '../utils/recentOrder'
import {
  tauriApi as rawTauriApi,
  isTauri,
  type AppConfig,
  type ChatModelConfig,
  type Countdown,
  type DashboardLayoutPreset,
  type DetachedSticky,
  type GeoLocation,
  type Note,
  type NoteFolder,
  type NoteTagRow,
  type Quote,
  type Resource,
  type ResourceSubcategory,
  type ResourceZone,
  type SudaCustomModuleConfig,
  type Snippet,
  type Sticky,
  type SystemInfo,
  type Tag,
  type Todo,
  type TodoAttachment,
  type RepeatRuleInput,
  type TodoOccurrence,
  type TodoTag,
  type TodoTagLink,
  type WeatherCurrent,
} from '../api/tauri'

// ---- 自写回声去抖（0.9.0 审查优化）----
// UI 写命令在 Rust 侧也广播 *-changed（与 agent 写库共用同一批事件）——本窗口刚写完
// 又被自己的事件触发一次全量重拉。这里按「命令 → 数据域」打点，事件到达时落在短暂
// 回声窗口内就跳过。未映射的命令不打点：agent/其它窗口的写入照常刷新，漏登记只是
// 多拉一次（无害，fail-open）。
const WRITE_CMD_DOMAIN: Record<string, string> = {
  // todos / todo-tags
  createTodo: 'todos', toggleTodo: 'todos', updateTodo: 'todos', deleteTodo: 'todos',
  scheduleTodo: 'todos', setTodoNotifyMode: 'todos', reorderTodoOrders: 'todos', moveTodoChild: 'todos', detachTodoChild: 'todos',
  setTodoDescription: 'todos', setTodoPinned: 'todos', setTodoRepeat: 'todos',
  completeTodoRecurring: 'todos', undoTodoRecurring: 'todos',
  createTodoTag: 'todoTags', updateTodoTag: 'todoTags', deleteTodoTag: 'todoTags', setTodoTags: 'todoTags',
  // notes（笔记/文件夹/标签的写都会触发 notes-changed 刷新链）
  createNoteIn: 'notes', updateNote: 'notes', trashNote: 'notes', restoreNote: 'notes',
  purgeNote: 'notes', deleteNote: 'notes', purgeAllTrashedNotes: 'notes',
  renameTag: 'notes', deleteTag: 'notes',
  createNoteFolder: 'notes', renameNoteFolder: 'notes', deleteNoteFolder: 'notes',
  reorderNoteFolders: 'notes', setNoteFolder: 'notes', setNoteIcon: 'notes',
  // snippets
  createSnippet: 'snippets', updateSnippet: 'snippets', deleteSnippet: 'snippets',
  toggleSnippetPin: 'snippets', recordSnippetCopy: 'snippets',
  // stickies
  saveSticky: 'stickies', detachSticky: 'stickies', saveDetachedSticky: 'stickies',
  toggleDetachedStickyPin: 'stickies', restoreDetachedSticky: 'stickies', deleteDetachedSticky: 'stickies',
  // countdowns
  createCountdown: 'countdowns', updateCountdown: 'countdowns', deleteCountdown: 'countdowns',
  resumeCountdown: 'countdowns', pauseCountdown: 'countdowns',
  floatCountdown: 'countdowns', unfloatCountdown: 'countdowns',
  // resources（资源/小类/分区写都会触发 resources-changed 刷新链）
  createResource: 'resources', updateResource: 'resources', deleteResource: 'resources',
  reorderResources: 'resources', launchResource: 'resources', openUrlWithBrowser: 'resources',
  launchResourceAsAdmin: 'resources', revealResourceInExplorer: 'resources',
  reorderResourcesZoned: 'resources', setResourcesZone: 'resources', openResourceInWindow: 'resources',
  createSubcategory: 'resources', renameSubcategory: 'resources', deleteSubcategory: 'resources',
  reorderSubcategories: 'resources', setDefaultSubcategory: 'resources',
  createZone: 'resources', renameZone: 'resources', deleteZone: 'resources',
  reorderZones: 'resources', setZoneScale: 'resources',
}
const SELF_WRITE_ECHO_MS = 150
const selfWriteAt: Record<string, number> = {}
function isSelfWriteEcho(domain: string): boolean {
  return Date.now() - (selfWriteAt[domain] ?? 0) < SELF_WRITE_ECHO_MS
}
/** 打点代理：访问写命令即记下发时刻（读命令直通）。tauriApi 方法都是对象字面量箭头函数，无 this 依赖 */
const tauriApi: typeof rawTauriApi = new Proxy(rawTauriApi, {
  get(target, prop) {
    const domain = WRITE_CMD_DOMAIN[String(prop)]
    if (domain) selfWriteAt[domain] = Date.now()
    return target[prop as keyof typeof target]
  },
})

// 浏览器预览环境的兜底默认值；真实默认由 Rust 端 shortcut.rs 决定
const IS_MAC_PREVIEW =
  typeof navigator !== 'undefined' &&
  (/Mac|iPhone|iPad/.test(navigator.userAgent) || /Mac|iPhone|iPad/.test(navigator.platform))
const DEFAULT_GLOBAL_SHORTCUT = IS_MAC_PREVIEW
  ? 'CommandOrControl+Shift+Space'
  : 'Ctrl+Shift+Space'
const DEFAULT_SEARCH_SHORTCUT = IS_MAC_PREVIEW ? 'CommandOrControl+K' : 'Ctrl+K'
const DEFAULT_CHAT_SHORTCUT = IS_MAC_PREVIEW ? 'CommandOrControl+Shift+K' : 'Ctrl+Shift+K'

interface StoreState {
  resources: Resource[]
  notes: Note[]
  /** 笔记文件夹树（速记改造；树由前端按 parent_id 组装） */
  noteFolders: NoteFolder[]
  todos: Todo[]
  /** 待办附件映射 todoId → attachments[]（随待办列表一次拉齐；exists 由后端现查） */
  todoAttachments: Record<number, TodoAttachment[]>
  stickies: Sticky[]
  detached: DetachedSticky[]
  countdowns: Countdown[]
  snippets: Snippet[]
  tags: Tag[]
  /** 笔记-标签关联（响应式：NoteFolderTree 标签筛选随它重算，修「新建标签后筛选不刷新」缺陷④） */
  noteTagRows: NoteTagRow[]
  /** 待办标签定义（与笔记标签 tags 是两套独立定义） */
  todoTags: TodoTag[]
  /** 待办-标签关联（前端构建筛选映射用） */
  todoTagLinks: TodoTagLink[]
  /** 速达小类定义（ADR 0012：各大类一套、单归属；category 为 null = 未归类） */
  resourceSubcategories: ResourceSubcategory[]
  /** 速达分区（「全部」tab 自定义成组陈列，跨大类；zone_id 为 null = 未分区） */
  zones: ResourceZone[]
  /** 常驻扩展的「在跑实例」id 清单（仅运行期，不落盘）：侧栏绿点与扩展中心「常驻」标签
   *  读它而非配置——「结束本次常驻」只销毁实例不动配置，绿点须随之熄灭 */
  keepAliveRunning: string[]
  config: AppConfig
  systemInfo: SystemInfo | null
  online: boolean
  weather: WeatherCurrent | null
  quote: Quote | null
  loaded: boolean
}

const state = reactive<StoreState>({
  resources: [],
  notes: [],
  noteFolders: [],
  todos: [],
  todoAttachments: {},
  stickies: [],
  detached: [],
  countdowns: [],
  snippets: [],
  tags: [],
  noteTagRows: [],
  todoTags: [],
  todoTagLinks: [],
  resourceSubcategories: [],
  zones: [],
  keepAliveRunning: [],
  config: {
    theme_mode: 'light',
    theme_preset: 'indigo',
    accent_color: null,
    sync_auto_enabled: false,
    wallpaper_path: '',
    wallpaper_blur: true,
    wallpaper_veil: 0.3,
    wallpaper_immersive: false,
    glass_opacity: 1,
    workbench_rounded: true,
    sidebar_toggle: false,
    sidebar_width: 220,
    window: {
      width: 1400,
      height: 900,
      x: null,
      y: null,
      always_on_top: false,
    },
    global_shortcut: DEFAULT_GLOBAL_SHORTCUT,
    dashboard_mid_content: 'countdown',
    dashboard_layout: '',
    dashboard_default_layout: '',
    dashboard_layout_presets: [],
    countdown_sound: false,
    clock_quote: '',
    notice_duration_ms: 5000,
    online_enabled: true,
    webview_mem_low_on_hide: true,
    weather_city: '',
    weather_lat: 0,
    weather_lng: 0,
    quote_source: 'online',
    chat_models: [],
    chat_panel_width: 420,
    chat_panel_open: false,
    chat_panel_side: 'right',
    chat_panel_height: 380,
    chat_panel_opacity: 1,
    chat_window_mode: false,
    chat_selected_model: '',
    chat_window_width: 460,
    chat_window_height: 640,
    chat_window_x: null,
    chat_window_y: null,
    chat_window_pinned: false,
    clipboard_shortcut: IS_MAC_PREVIEW ? 'CommandOrControl+Alt+V' : 'Ctrl+`',
    search_shortcut: DEFAULT_SEARCH_SHORTCUT,
    chat_shortcut: DEFAULT_CHAT_SHORTCUT,
    notes_shortcut: IS_MAC_PREVIEW ? 'CommandOrControl+Shift+N' : 'Ctrl+Shift+N',
    shot_shortcut: IS_MAC_PREVIEW ? 'CommandOrControl+Shift+A' : 'Ctrl+Shift+A',
    recorder_shortcut: IS_MAC_PREVIEW ? 'CommandOrControl+Shift+G' : 'Ctrl+Shift+G',
    recorder_save_dir: '',
    recorder_fps: 20,
    global_shortcut_enabled: true,
    clipboard_shortcut_enabled: true,
    search_shortcut_enabled: true,
    chat_shortcut_enabled: true,
    notes_shortcut_enabled: true,
    shot_shortcut_enabled: true,
    recorder_shortcut_enabled: true,
    note_trash_retention_days: 0,
    clipboard_max_items: 500,
    clipboard_ttl_days: 7,
    clipboard_paused: false,
    clipboard_paste_method: 'auto',
    suda_web_open_mode: 'panel',
    suda_custom_modules: [],
    sys_monitor_metrics: [],
    suda_panel_toolbar: false,
    suda_icon_scale: 1,
    suda_zone_cols: 3,
    suda_zone_rows: 2,
    recent_manual_order: [],
    recent_manual_at: 0,
    clipboard_image_enabled: true,
    clipboard_file_enabled: true,
    font_scale: 1,
    font_sticky: 1,
    font_notes: 1,
    font_prompt: 1,
    font_todo: 1,
    note_editor_mode: 'wysiwyg',
    note_ai_model: '',
    runtime_strategy: 'auto',
    service_auto_trust: false,
    sidebar_extensions: [],
    extension_open_modes: {},
    extension_link_modes: {},
    extension_keep_alive: [],
    extension_autostart: [],
    titlebar_widget_border: true,
    titlebar_widget_positions: {},
    extension_row_click: 'detail',
    run_at_startup: false,
    auto_update_enabled: true,
    update_interval_hours: 4,
    skipped_update_version: '',
    update_snooze_until_ms: 0,
    floating_ball_enabled: true,
    floating_ball_auto_hide: true,
    floating_ball_with_main: false,
    floating_ball_buttons: [
      'view:dashboard',
      'view:notes',
      'view:suda',
      'act:search',
      'act:clipboard',
      'view:settings',
    ],
    floating_ball_x: null,
    floating_ball_y: null,
    floating_ball_idle_spin: false,
    agent_permission_mode: 'ask',
    agent_about_me: '',
    agent_prompt_on_dangerous: false,
    agent_ext_tools_enabled: true,
    agent_ext_tool_grants: {},
    agent_compact_threshold_chars: 80000,
    agent_compact_keep_turns: 3,
    agent_turn_budget_enabled: false,
    agent_turn_timeout_secs: 600,
    agent_turn_token_budget: 500000,
  },
  systemInfo: null,
  online: false,
  weather: null,
  quote: null,
  loaded: false,
})

export function useStore() {
  async function loadInitialData() {
    if (!isTauri()) return
    // get_initial_data 不含 snippets，并行单独拉取；后端命令未就绪时兜底为空列表
    const [data, snippets] = await Promise.all([
      tauriApi.getInitialData(),
      tauriApi.listSnippets().catch(() => [] as Snippet[]),
    ])
    state.resources = data.resources
    state.notes = data.notes
    state.noteFolders = data.note_folders
    state.todos = data.todos
    state.stickies = data.stickies
    state.detached = data.detached
    state.tags = data.tags
    state.config = data.config
    state.snippets = snippets
    state.countdowns = data.countdowns
    state.loaded = true
    // 待办标签与关联单独拉（不进 get_initial_data：老库/老版本兼容面更小）
    void refreshTodoTags()
    // 待办附件映射随启动装载一次
    void refreshTodoAttachments()
    // 笔记-标签关联单独拉（NoteFolderTree 标签筛选的数据源，响应式）
    void refreshNoteTagRows()
    // 速达小类单独拉（同上）
    void refreshSubcategories()
    // 速达分区单独拉（同上）
    void refreshZones()
    setupDataChangeListeners()
  }

  // ---- 跨窗口数据刷新（0.9.0 修复）----
  // agent 工具在 Rust 侧直接改库，改完广播 *-changed 事件（与 UI 命令同名）。
  // 每个窗口订阅一份：AI 建的待办/笔记等立即出现在本窗口，其它窗口同样生效。
  let changeListenersReady = false
  function setupDataChangeListeners() {
    if (changeListenersReady || !isTauri()) return
    changeListenersReady = true
    void import('@tauri-apps/api/event').then(({ listen }) => {
      void listen('todos-changed', () => { if (!isSelfWriteEcho('todos')) void refreshTodos() })
      void listen('todo-tags-changed', () => { if (!isSelfWriteEcho('todoTags')) void refreshTodoTags() })
      void listen('notes-changed', () => {
        if (isSelfWriteEcho('notes')) return
        void refreshNotes()
        void refreshNoteFolders()
        void refreshNoteTagRows()
      })
      void listen('snippets-changed', () => { if (!isSelfWriteEcho('snippets')) void loadSnippets() })
      void listen('stickies-changed', () => { if (!isSelfWriteEcho('stickies')) void refreshStickies() })
      void listen('countdowns-changed', () => { if (!isSelfWriteEcho('countdowns')) void refreshCountdowns() })
      void listen('resources-changed', () => {
        if (isSelfWriteEcho('resources')) return
        void refreshResources()
        void refreshSubcategories()
      })
      // 云同步引擎应用了远端变更（Rust 直写库，不走 *-changed 命令通道，见 docs/sync-protocol.md §6.4）：
      // 不做 isSelfWriteEcho 判断——同步写库与 UI 命令无关，直接全量重载相关数据
      void listen('sync-applied', () => {
        void refreshTodos()
        void refreshTodoTags()
        void refreshNotes()
        void refreshNoteFolders()
        void refreshNoteTagRows()
      })
    })
  }

  /** 速达资源全量重拉（resources-changed：agent 建的资源/小类即时可见） */
  async function refreshResources() {
    if (!isTauri()) return
    try {
      state.resources = await tauriApi.listResources()
    } catch {
      // 拉取失败保持现状，不打扰
    }
  }

  // ---- 提示词百宝箱 ----
  // 与后端 repo/snippet.rs 排序一致：置顶 → 复制次数 → 最近复制 → id 倒序
  function sortSnippets() {
    state.snippets.sort((a, b) => {
      if (a.is_pinned !== b.is_pinned) return a.is_pinned ? -1 : 1
      if (a.copy_count !== b.copy_count) return b.copy_count - a.copy_count
      if (a.last_copied_at !== b.last_copied_at) {
        return b.last_copied_at.localeCompare(a.last_copied_at)
      }
      return b.id - a.id
    })
  }

  function replaceSnippet(updated: Snippet) {
    const idx = state.snippets.findIndex((x) => x.id === updated.id)
    if (idx >= 0) state.snippets[idx] = updated
    else state.snippets.push(updated)
    sortSnippets()
  }

  function localSnippet(title: string, content: string, tags: string[] = []): Snippet {
    const now = new Date().toISOString()
    return {
      id: Date.now(),
      title,
      content,
      tags,
      is_pinned: false,
      copy_count: 0,
      last_copied_at: '',
      created_at: now,
      updated_at: now,
    }
  }

  async function loadSnippets() {
    if (!isTauri()) return
    state.snippets = await tauriApi.listSnippets()
  }

  async function addSnippet(title: string, content: string, tags: string[] = []) {
    const s = isTauri()
      ? await tauriApi.createSnippet(title, content, tags)
      : localSnippet(title, content, tags)
    state.snippets.push(s)
    sortSnippets()
    return s
  }

  async function editSnippet(id: number, title: string, content: string, tags: string[] = []) {
    const s = isTauri()
      ? await tauriApi.updateSnippet(id, title, content, tags)
      : { ...(state.snippets.find((x) => x.id === id) ?? localSnippet(title, content)), title, content, tags, updated_at: new Date().toISOString() }
    replaceSnippet(s)
    return s
  }

  async function removeSnippet(id: number) {
    if (isTauri()) await tauriApi.deleteSnippet(id)
    state.snippets = state.snippets.filter((x) => x.id !== id)
  }

  async function toggleSnippetPin(id: number) {
    if (!isTauri()) {
      const cur = state.snippets.find((x) => x.id === id)
      if (!cur) return null
      replaceSnippet({ ...cur, is_pinned: !cur.is_pinned, updated_at: new Date().toISOString() })
      return state.snippets.find((x) => x.id === id) ?? null
    }
    const updated = await tauriApi.toggleSnippetPin(id)
    replaceSnippet(updated)
    return updated
  }

  async function togglePromptFloat() {
    if (!isTauri()) return
    await tauriApi.togglePromptFloat()
  }

  async function toggleTodoFloat() {
    if (!isTauri()) return
    await tauriApi.toggleTodoFloat()
  }

  async function toggleFloatPin(label: string, value: boolean) {
    if (!isTauri()) return
    await tauriApi.toggleFloatPin(label, value)
  }

  async function recordSnippetCopy(id: number) {
    if (!isTauri()) {
      const cur = state.snippets.find((x) => x.id === id)
      if (!cur) return null
      const now = new Date().toISOString()
      replaceSnippet({ ...cur, copy_count: cur.copy_count + 1, last_copied_at: now, updated_at: now })
      return state.snippets.find((x) => x.id === id) ?? null
    }
    const updated = await tauriApi.recordSnippetCopy(id)
    replaceSnippet(updated)
    return updated
  }

  // ---- 速达资源 ----
  async function addResource(payload: {
    kind: 'app' | 'web' | 'file'
    name: string
    target: string
    category?: string | null
    icon?: string | null
    args?: string | null
    zoneId?: number | null
    description?: string | null
    remark?: string | null
    remarkLabel?: string | null
    /** 仅 kind=app：命令模式（issue #57） */
    isCommand?: boolean
    /** 仅 kind=app：允许多开（issue #64） */
    allowMulti?: boolean
  }) {
    const r = await tauriApi.createResource(payload)
    state.resources.push(r)
    return r
  }

  async function editResource(payload: {
    id: number
    kind: 'app' | 'web' | 'file'
    name: string
    target: string
    category?: string | null
    icon?: string | null
    args?: string | null
    zoneId?: number | null
    description?: string | null
    remark?: string | null
    remarkLabel?: string | null
    /** 仅 kind=app：命令模式；不传 = 后端保持原值 */
    isCommand?: boolean
    /** 仅 kind=app：允许多开；不传 = 后端保持原值 */
    allowMulti?: boolean
  }) {
    const r = await tauriApi.updateResource(payload)
    const idx = state.resources.findIndex((x) => x.id === r.id)
    if (idx >= 0) state.resources[idx] = r
    return r
  }

  async function removeResource(id: number) {
    await tauriApi.deleteResource(id)
    state.resources = state.resources.filter((x) => x.id !== id)
  }

  /** 拖拽排序：整表按传入 id 顺序写 sort_order（ids[i] → i），本地乐观更新 + 后端持久化 */
  async function reorderResources(ids: number[]) {
    const rank = new Map(ids.map((id, i) => [id, i]))
    state.resources = state.resources
      .map((r) => ({ ...r, sort_order: rank.get(r.id) ?? Number.MAX_SAFE_INTEGER }))
      .sort((a, b) => a.sort_order - b.sort_order)
      .map((r, i) => ({ ...r, sort_order: i }))
    if (isTauri()) await tauriApi.reorderResources(ids)
  }

  /**
   * 拖拽排序（子序列口径）：只调整「可见项」之间的相对顺序——可见项占住它们在全表里的原有
   * 槽位，其余资源不动。速达页大类/小类筛选下的拖拽与工作台速达卡片共用：卡片只显示某个
   * 子集（如只有应用、只有某分区）时，不能把子集外的资源挤到后面去。
   */
  async function reorderResourcesVisible(visibleIds: number[]) {
    const visible = new Set(visibleIds)
    const all = state.resources
    const slots: number[] = []
    all.forEach((r, i) => {
      if (visible.has(r.id)) slots.push(i)
    })
    const result = all.map((r) => r.id)
    visibleIds.forEach((id, k) => {
      const slot = slots[k]
      if (slot != null) result[slot] = id
    })
    await reorderResources(result)
  }

  // ---- 工作台「最近使用」卡片的手动排序（口径见 utils/recentOrder.ts）----

  /** 拖拽落盘：可见项的新顺序成为手动序；此前固定但本次不可见的条目保留在后 */
  async function setRecentManualOrder(visibleIds: number[]) {
    const prevOrder = state.config.recent_manual_order
    const prevAt = state.config.recent_manual_at
    const alive = new Set(state.resources.map((r) => r.id))
    state.config.recent_manual_order = buildRecentManualOrder(visibleIds, prevOrder, alive)
    state.config.recent_manual_at = Date.now()
    if (!isTauri()) return
    try {
      await tauriApi.saveConfig(state.config)
    } catch (e) {
      state.config.recent_manual_order = prevOrder
      state.config.recent_manual_at = prevAt
      throw e
    }
  }

  /** 恢复按最近使用自动排序（清掉手动序） */
  async function resetRecentManualOrder() {
    const prevOrder = state.config.recent_manual_order
    const prevAt = state.config.recent_manual_at
    state.config.recent_manual_order = []
    state.config.recent_manual_at = 0
    if (!isTauri()) return
    try {
      await tauriApi.saveConfig(state.config)
    } catch (e) {
      state.config.recent_manual_order = prevOrder
      state.config.recent_manual_at = prevAt
      throw e
    }
  }

  /**
   * 打开资源。网页条目按 `suda_web_open_mode` 分流（ADR 0011）：
   * - panel → 派发 CustomEvent 交 index.vue 切到内嵌面板视图（store 不持有视图状态；
   *   最近使用由 suda_panel_show 在后端写）
   * - window → 独立应用内浏览器窗口池（后端 suda_browser_open 写最近使用）
   * - system → 系统默认浏览器（走 launch_resource 的后端 open_url）
   * 应用/文件维持系统路径 launch_resource。
   */
  async function launchResource(id: number) {
    const r = state.resources.find((x) => x.id === id)
    // smb/ftp 等远程协议只有系统能打开（webview 内嵌面板/应用内浏览器都导航不了），
    // 走后端 launch_resource 的 open_url（smb 自动转 UNC 交资源管理器）
    if (r && r.kind === 'web' && isTauri() && isHttpWebTarget(r.target)) {
      if (state.config.suda_web_open_mode === 'window') {
        await tauriApi.sudaBrowserOpen(id)
        r.last_launched_at = new Date().toISOString()
        return
      }
      if (state.config.suda_web_open_mode !== 'system') {
        window.dispatchEvent(
          new CustomEvent('suda-open-web-panel', { detail: { id, url: r.target, name: r.name } }),
        )
        // 与 window 分支同口径：后端 suda_panel_show 落库，这里同步本地时间戳，
        // 否则「常用」/最近使用要等下次刷新才重排
        r.last_launched_at = new Date().toISOString()
        return
      }
      // system → 落到下方 launchResource：后端 open_url 交系统默认浏览器并写最近使用
    }
    await tauriApi.launchResource(id)
    if (r) r.last_launched_at = new Date().toISOString()
  }

  /** 用指定浏览器打开网页资源（browserExe 来自 listInstalledBrowsers） */
  async function openResourceInBrowser(id: number, browserExe: string) {
    await tauriApi.openUrlWithBrowser(id, browserExe)
    const r = state.resources.find((x) => x.id === id)
    if (r) r.last_launched_at = new Date().toISOString()
  }

  /** 以管理员身份启动「程序」资源（UAC 确认；网页/文件由后端拒绝） */
  async function launchResourceAsAdmin(id: number) {
    await tauriApi.launchResourceAsAdmin(id)
    const r = state.resources.find((x) => x.id === id)
    if (r) r.last_launched_at = new Date().toISOString()
  }

  /** 在资源管理器中打开资源所在位置并选中（网页资源由后端拒绝） */
  async function revealResourceInExplorer(id: number) {
    await tauriApi.revealResourceInExplorer(id)
  }

  // ---- 速达小类（ADR 0012）----
  async function refreshSubcategories() {
    if (!isTauri()) return
    state.resourceSubcategories = await tauriApi.listSubcategories()
  }

  function subcategoriesOf(kind: 'app' | 'web' | 'file'): ResourceSubcategory[] {
    return state.resourceSubcategories.filter((s) => s.kind === kind)
  }

  /** 大类的默认小类名：is_default 优先，否则排序最前；该大类还没有小类时 null（未归类） */
  function defaultSubcategoryName(kind: 'app' | 'web' | 'file'): string | null {
    const subs = subcategoriesOf(kind)
    if (!subs.length) return null
    return (subs.find((s) => s.is_default) ?? subs[0]).name
  }

  async function addSubcategory(kind: 'app' | 'web' | 'file', name: string) {
    const sub = await tauriApi.createSubcategory(kind, name)
    state.resourceSubcategories.push(sub)
    return sub
  }

  /** 改名级联：后端单事务同步资源条目，本地按同口径推演 */
  async function editSubcategory(id: number, name: string) {
    await tauriApi.renameSubcategory(id, name)
    const sub = state.resourceSubcategories.find((s) => s.id === id)
    if (!sub) return
    const old = sub.name
    sub.name = name
    for (const r of state.resources) {
      if (r.kind === sub.kind && r.category === old) r.category = name
    }
  }

  /** 删除小类：条目改挂默认小类（删默认时按排序最前晋升，与后端口径一致）；删空回未归类 */
  async function removeSubcategory(id: number) {
    const sub = state.resourceSubcategories.find((s) => s.id === id)
    await tauriApi.deleteSubcategory(id)
    state.resourceSubcategories = state.resourceSubcategories.filter((s) => s.id !== id)
    if (!sub) return
    const subs = subcategoriesOf(sub.kind)
    const fallback = subs.find((s) => s.is_default) ?? subs[0] ?? null
    for (const r of state.resources) {
      if (r.kind === sub.kind && r.category === sub.name) {
        r.category = fallback ? fallback.name : null
      }
    }
  }

  async function reorderSubcategories(kind: 'app' | 'web' | 'file', ids: number[]) {
    const rank = new Map(ids.map((id, i) => [id, i]))
    state.resourceSubcategories = state.resourceSubcategories
      .map((s) => (s.kind === kind ? { ...s, sort_order: rank.get(s.id) ?? s.sort_order } : s))
      .sort((a, b) => a.sort_order - b.sort_order)
    if (isTauri()) await tauriApi.reorderSubcategories(kind, ids)
  }

  async function setDefaultSubcategory(id: number) {
    await tauriApi.setDefaultSubcategory(id)
    const target = state.resourceSubcategories.find((s) => s.id === id)
    if (!target) return
    for (const s of state.resourceSubcategories) {
      if (s.kind === target.kind) s.is_default = s.id === id
    }
  }

  // ---- 速达分区（「全部」tab 自定义成组陈列，独立于小类）----
  async function refreshZones() {
    if (!isTauri()) return
    state.zones = await tauriApi.listZones()
  }

  /** 新建分区：后端落尾部（sort_order=max+1） */
  async function addZone(name: string) {
    const z = await tauriApi.createZone(name)
    state.zones.push(z)
    return z
  }

  /** 改名：资源按 id 关联，本地无需级联 */
  async function editZone(id: number, name: string) {
    await tauriApi.renameZone(id, name)
    const z = state.zones.find((x) => x.id === id)
    if (z) z.name = name
  }

  /** 删除分区：后端单事务把成员 zone_id 置 NULL，本地同口径推演；返回被移出的成员 id 快照 */
  async function removeZone(id: number) {
    const memberIds = state.resources.filter((r) => r.zone_id === id).map((r) => r.id)
    await tauriApi.deleteZone(id)
    state.zones = state.zones.filter((z) => z.id !== id)
    for (const r of state.resources) {
      if (r.zone_id === id) r.zone_id = null
    }
    return memberIds
  }

  async function reorderZones(ids: number[]) {
    const rank = new Map(ids.map((id, i) => [id, i]))
    state.zones = state.zones
      .map((z) => ({ ...z, sort_order: rank.get(z.id) ?? z.sort_order }))
      .sort((a, b) => a.sort_order - b.sort_order)
    if (isTauri()) await tauriApi.reorderZones(ids)
  }

  /** 调整分区框尺寸（卡片格数；乐观更新 + 持久化） */
  async function resizeZone(id: number, cols: number, rows: number) {
    const z = state.zones.find((x) => x.id === id)
    if (!z || (z.cols === cols && z.rows === rows)) return
    z.cols = cols
    z.rows = rows
    if (isTauri()) await tauriApi.resizeZone(id, cols, rows)
  }

  /** 统一设置全部分区尺寸（issue #62，顶部「分区尺寸」选择器）：
   *  乐观更新所有分区 cols/rows + 记为新建分区默认（config）并落盘；之后仍可用把手单区覆盖 */
  async function setSudaZoneSize(cols: number, rows: number) {
    const c = Math.min(12, Math.max(1, Math.trunc(cols)))
    const r = Math.min(12, Math.max(1, Math.trunc(rows)))
    state.config.suda_zone_cols = c
    state.config.suda_zone_rows = r
    for (const z of state.zones) {
      z.cols = c
      z.rows = r
    }
    if (!isTauri()) return
    await tauriApi.saveConfig(state.config)
    await tauriApi.resizeAllZones(c, r)
  }

  /** 分区级图标缩放覆盖（issue #37）：null = 清除覆盖、跟随全局 suda_icon_scale（乐观更新 + 持久化） */
  async function setZoneScale(id: number, scale: number | null) {
    const z = state.zones.find((x) => x.id === id)
    if (!z || z.scale === scale) return
    z.scale = scale
    if (isTauri()) await tauriApi.setZoneScale(id, scale)
  }

  /** 批量改分区归属（右键移动/删分区撤销），不动 sort_order */
  async function setResourcesZone(ids: number[], zoneId: number | null) {
    if (isTauri()) await tauriApi.setResourcesZone(ids, zoneId)
    const set = new Set(ids)
    for (const r of state.resources) {
      if (set.has(r.id)) r.zone_id = zoneId
    }
  }

  /**
   * 分区模式拖拽的原子写回：entries 顺序即全表新 sort_order（ids[i] → i），
   * 每项携带目标分区。本地乐观更新与后端同口径：sort_order 与 zone_id 一次到位。
   */
  async function reorderResourcesZoned(entries: { id: number; zoneId: number | null }[]) {
    const zoneOf = new Map(entries.map((e) => [e.id, e.zoneId]))
    const rank = new Map(entries.map((e, i) => [e.id, i]))
    state.resources = state.resources
      .map((r) => ({
        ...r,
        zone_id: zoneOf.has(r.id) ? (zoneOf.get(r.id) as number | null) : r.zone_id,
        sort_order: rank.get(r.id) ?? Number.MAX_SAFE_INTEGER,
      }))
      .sort((a, b) => a.sort_order - b.sort_order)
      .map((r, i) => ({ ...r, sort_order: i }))
    if (isTauri()) await tauriApi.reorderResourcesZoned(entries)
  }

  /** 网页默认打开方式（ADR 0011：panel=内嵌面板 / window=独立窗口 / system=系统默认浏览器） */
  async function setSudaWebOpenMode(mode: 'panel' | 'window' | 'system') {
    state.config.suda_web_open_mode = mode
    if (!isTauri()) return
    // 专属命令自带校验 + 配置锁落盘，不必再 saveConfig 整体写一遍（双写已去）
    await tauriApi.setSudaWebOpenMode(mode)
  }

  /** 速记 AI 深度整理模型（''=自动）：设置「功能 → 速记」配置；无专属命令，saveConfig 整体落盘 */
  async function setNoteAiModel(v: string) {
    state.config.note_ai_model = v
    if (!isTauri()) return
    await tauriApi.saveConfig(state.config)
  }

  /** 云同步「自动同步」开关：专属命令锁内落盘（不走 saveConfig 整体写，双写已去） */
  async function setSyncAutoEnabled(enabled: boolean) {
    state.config.sync_auto_enabled = enabled
    if (!isTauri()) return
    await tauriApi.setSyncAutoEnabled(enabled)
  }

  /** 显式以独立应用内浏览器窗口打开网页资源（右键菜单，绕过默认打开方式） */
  async function openResourceInWindow(id: number) {
    await tauriApi.sudaBrowserOpen(id)
    const r = state.resources.find((x) => x.id === id)
    if (r) r.last_launched_at = new Date().toISOString()
  }

  /** 显式以内嵌面板打开网页资源（与 launchResource 的 panel 分流同一条事件通道） */
  function openWebPanel(id: number) {
    const r = state.resources.find((x) => x.id === id)
    if (!r || r.kind !== 'web') return
    window.dispatchEvent(
      new CustomEvent('suda-open-web-panel', { detail: { id, url: r.target, name: r.name } }),
    )
  }

  /** 工作台「自定义速达」槽位内容配置（suda1..suda4）：未配置过返回 undefined */
  function sudaCustomConfigOf(id: string): SudaCustomModuleConfig | undefined {
    return state.config.suda_custom_modules?.find((m) => m.id === id)
  }

  /** 保存「自定义速达」槽位配置（upsert；用户可编辑项，随 config 整体落盘） */
  async function saveSudaCustomModule(cfg: SudaCustomModuleConfig) {
    const list = state.config.suda_custom_modules
    const i = list.findIndex((m) => m.id === cfg.id)
    if (i >= 0) list[i] = cfg
    else list.push(cfg)
    if (!isTauri()) return
    await tauriApi.saveConfig(state.config)
  }

  /** 内嵌面板工具栏显隐（默认不显示；隐藏时整个面板区域只渲染网页） */
  async function setSudaPanelToolbar(v: boolean) {
    state.config.suda_panel_toolbar = v
    if (!isTauri()) return
    await tauriApi.saveConfig(state.config)
  }

  /** 速达全局图标缩放档位（issue #37）：0.6 特小 / 0.8 小 / 1.0 标准 / 1.2 大 / 1.4 特大（乐观更新 + 持久化） */
  async function setSudaIconScale(scale: number) {
    state.config.suda_icon_scale = scale
    if (!isTauri()) return
    await tauriApi.saveConfig(state.config)
  }

  // ---- 笔记（速记改造：文件夹树 / 回收站 / 响应式标签映射） ----
  function localNote(id: number, title: string, content: string, folderId: number | null, kind = 'text'): Note {
    const now = new Date().toISOString()
    return { id, title, content, folder_id: folderId, source_url: '', deleted_at: null, icon: null, sort_order: null, kind, created_at: now, updated_at: now }
  }

  /** 新建笔记：folderId = 当前选中文件夹（null = 树根落根），初始正文同事务写入（修缺陷②） */
  async function addNote(title: string, folderId: number | null = null, content = '') {
    const n = isTauri()
      ? await tauriApi.createNoteIn(title, content, folderId, '')
      : localNote(Date.now(), title, content, folderId)
    state.notes.unshift(n)
    return n
  }

  /** 新建表格笔记（速记「表格」形态）：url 为 importNoteSheet 返回的 xhub-sheet 协议 URL，
   *  文件本体已落 notes/files/，这里只建笔记行 */
  async function addSheetNote(title: string, url: string, folderId: number | null = null) {
    const n = isTauri()
      ? await tauriApi.createSheetNote(title, url, folderId)
      : localNote(Date.now(), title, url, folderId, 'sheet')
    state.notes.unshift(n)
    return n
  }

  async function saveNote(id: number, title: string, content: string) {
    const n = isTauri()
      ? await tauriApi.updateNote(id, title, content)
      : localNote(id, title, content, state.notes.find((x) => x.id === id)?.folder_id ?? null)
    const idx = state.notes.findIndex((x) => x.id === id)
    if (idx >= 0) state.notes[idx] = n
    return n
  }

  /** 移入回收站（软删）。从活列表移除；刷新标签关联（被删笔记的关联行仍在映射里也无妨，筛选按活笔记取交集） */
  async function trashNote(id: number) {
    if (isTauri()) await tauriApi.trashNote(id)
    state.notes = state.notes.filter((x) => x.id !== id)
  }

  /** 回收站还原 */
  async function restoreNote(id: number) {
    if (!isTauri()) return
    await tauriApi.restoreNote(id)
    // 先把这条的全量（含正文）放进活列表再走 refreshNotes 合并：list_notes 只有元信息，
    // 直接整表刷新会让还原的笔记以空正文进 store——切到它时空正文回写库 = 丢稿
    const full = await tauriApi.getNote(id).catch(() => null)
    if (full) state.notes = [full, ...state.notes.filter((x) => x.id !== id)]
    await refreshNotes()
  }

  /** 永久删除（回收站内；也用于「新建后未输入即切走」的空笔记自清理） */
  async function purgeNote(id: number) {
    if (isTauri()) await tauriApi.purgeNote(id)
    state.notes = state.notes.filter((x) => x.id !== id)
  }

  async function loadTrashedNotes() {
    if (!isTauri()) return [] as Note[]
    return tauriApi.listTrashedNotes()
  }

  /** 旧删除入口（硬删语义）：保留给既有调用方，UI 删除一律走 trashNote */
  async function removeNote(id: number) {
    if (isTauri()) await tauriApi.deleteNote(id)
    state.notes = state.notes.filter((x) => x.id !== id)
  }

  /** 剪贴板浮层 / AI 助手工具 / 云同步等外部写入后，主窗口刷新笔记列表（仅拉元信息，轻量）。
   *  标签关联一并刷新：外部进程改标签时筛选映射也要跟上。
   *  ⚠️ list_notes 不含正文：必须按 id 合并保留本地已知 content，整表替换会把所有
   *  笔记正文清空、编辑器下次切笔记把空正文写回库 = 永久丢稿。
   *  ⚠️ 但「保留本地正文」的判据必须是 **updated_at 没变**（`needsFullNoteFetch`）：
   *  只按 id 命中就沿用旧正文，会让外部写入永远进不了界面——AI 助手说「已记录」、
   *  速记树里搜不到（筛选搜的是 content）、点开还是旧文，重启才出现（2026-11-04 排查）。
   *  外部新建的条目本来就进不了 byId，同样走这条补拉分支。 */
  async function refreshNotes() {
    if (!isTauri()) return
    const meta = await tauriApi.listNotes()
    const byId = new Map(state.notes.map((n) => [n.id, n]))
    state.notes = await Promise.all(
      meta.map(async (m) => {
        const old = byId.get(m.id)
        // 版本没变：本地正文即最新，省掉一条 get_note
        if (!needsFullNoteFetch(old, m)) return { ...m, content: old!.content }
        // 外部改过/新建：单条补拉全量。拉失败时保留本地正文（旧文总比空文安全——
        // 空文会被编辑器写回库），本地也没有就只能是元信息（正文为空直到下次打开）
        const full = await tauriApi.getNote(m.id).catch(() => null)
        if (full) return full
        return old ? { ...m, content: old.content } : m
      }),
    )
    void refreshNoteTagRows()
  }

  /** 笔记-标签关联（NoteFolderTree 标签筛选数据源；响应式存 state，修缺陷④） */
  async function refreshNoteTagRows() {
    if (!isTauri()) return
    state.noteTagRows = await tauriApi.listNoteTags()
  }

  // ---- 笔记文件夹 ----
  async function createNoteFolder(name: string, parentId: number | null) {
    const f = isTauri()
      ? await tauriApi.createNoteFolder(name, parentId)
      : { id: Date.now(), name, parent_id: parentId, sort_order: 0, builtin: false, created_at: new Date().toISOString() }
    state.noteFolders.push(f)
    return f
  }

  const DIARY_FOLDER_NAME = '日记'

  /** 标题缺省 = 入库时刻的「年月日 时:分:秒」（工作台日记卡口径） */
  function formatDiaryTitle(d: Date): string {
    const p = (n: number) => String(n).padStart(2, '0')
    return `${d.getFullYear()}年${d.getMonth() + 1}月${d.getDate()}日 ${p(d.getHours())}:${p(d.getMinutes())}:${p(d.getSeconds())}`
  }

  /** 存入速记「日记」文件夹：树根按名查找、缺失即建（普通文件夹，改删自由）。
   *  工作台日记卡与待办视图「加日记」共用这一份，勿再各写一套查找逻辑 */
  async function saveDiaryEntry(content: string, title?: string) {
    let folder = state.noteFolders.find(
      (f) => f.parent_id == null && f.name === DIARY_FOLDER_NAME,
    )
    if (!folder) folder = await createNoteFolder(DIARY_FOLDER_NAME, null)
    return addNote(title ?? formatDiaryTitle(new Date()), folder.id, content)
  }

  async function renameNoteFolder(id: number, name: string) {
    if (isTauri()) await tauriApi.renameNoteFolder(id, name)
    const f = state.noteFolders.find((x) => x.id === id)
    if (f) f.name = name
  }

  /** 删除文件夹：后端把子文件夹与笔记上移一级；前端重拉文件夹与笔记对齐 */
  async function deleteNoteFolder(id: number) {
    if (isTauri()) await tauriApi.deleteNoteFolder(id)
    await Promise.all([refreshNoteFolders(), refreshNotes()])
  }

  async function refreshNoteFolders() {
    if (!isTauri()) return
    state.noteFolders = await tauriApi.listNoteFolders()
  }

  /** 文件夹拖拽落点原子写回（后端做环检测）；本地同步位置便于即时反馈 */
  async function reorderNoteFolders(moves: { id: number; parent_id: number | null; sort_order: number }[]) {
    if (isTauri()) await tauriApi.reorderNoteFolders(moves)
    for (const m of moves) {
      const f = state.noteFolders.find((x) => x.id === m.id)
      if (f) {
        f.parent_id = m.parent_id
        f.sort_order = m.sort_order
      }
    }
  }

  /** 移动单条笔记到文件夹（folderId = null 回树根）。跨组移动清空手动排序位（后端同口径），
   *  带着原组位置值进新组会按数值插进新组中间，落点不可预期 */
  async function setNoteFolder(noteId: number, folderId: number | null) {
    if (isTauri()) await tauriApi.setNoteFolder(noteId, folderId)
    const n = state.notes.find((x) => x.id === noteId)
    if (n) {
      n.folder_id = folderId
      n.sort_order = null
    }
  }

  /** 笔记组内拖拽排序：orderedIds 顺序即目标分组（文件夹/树根）的完整新顺序。
   *  逐条回写 sort_order（树的组内排序是 computed，值更新即重排） */
  async function reorderNotes(orderedIds: number[]) {
    if (isTauri()) await tauriApi.reorderNoteOrders(orderedIds)
    const order = new Map(orderedIds.map((id, i) => [id, i + 1]))
    for (const n of state.notes) {
      const v = order.get(n.id)
      if (v != null) n.sort_order = v
    }
  }

  /** 设置/清除笔记自定义树图标（emoji；icon = null 恢复默认） */
  async function setNoteIcon(id: number, icon: string | null) {
    if (isTauri()) await tauriApi.setNoteIcon(id, icon)
    const n = state.notes.find((x) => x.id === id)
    if (n) n.icon = icon
  }

  /** 一键清空回收站（调用方先确认），返回清除条数 */
  async function purgeAllTrashedNotes() {
    if (!isTauri()) return 0
    return tauriApi.purgeAllTrashedNotes()
  }

  /** 笔记标签改名/删除后同步本地定义（归属不动） */
  async function renameTag(id: number, name: string) {
    if (isTauri()) await tauriApi.renameTag(id, name)
    const t = state.tags.find((x) => x.id === id)
    if (t) t.name = name
  }

  async function deleteTag(id: number) {
    if (isTauri()) await tauriApi.deleteTag(id)
    state.tags = state.tags.filter((x) => x.id !== id)
    // 关联行清理交给 refreshNoteTagRows（删除只解关联）
    void refreshNoteTagRows()
  }

  async function searchAll(keyword: string) {
    if (!isTauri()) return { resources: [] as Resource[], notes: [] as Note[], todos: [] as Todo[] }
    return tauriApi.searchAll(keyword)
  }

  // ---- 待办 ----
  // 浏览器预览兜底 id：Date.now() 会因同毫秒创建父子待办而撞 id，追加序列保证唯一
  let previewTodoSeq = 0
  async function createTodo(
    title: string,
    parentId: number | null = null,
    createdAt?: string,
  ) {
    const t = isTauri()
      ? await tauriApi.createTodo(title, parentId, createdAt)
      : {
          id: Date.now() + ++previewTodoSeq,
          title,
          done: false,
          priority: 0,
          // 新建默认落「不重要不紧急」；象限无自动重算（迁移/默认口径见 db.rs backfill_quadrant）
          quadrant: 4,
          created_at: createdAt ?? new Date().toISOString(),
          updated_at: new Date().toISOString(),
          completed_at: null,
          due_at: null,
          remind_at: null,
          remind_fired: false,
          parent_id: parentId,
          sort_order: null,
          description: '',
          pinned: false,
          repeat_mode: 'once' as const,
          repeat_every: null,
          repeat_unit: null,
          repeat_weekdays: null,
          repeat_month_day: null,
          repeat_month_nth: null,
          repeat_end_mode: null,
          repeat_end_at: null,
          repeat_count: null,
          repeat_done_count: 0,
          repeat_last_done_at: null,
          remind_notify_mode: '',
        }
    state.todos.push(t)
    // 顶级待办落入「手动排序过」的分组时（组内已有 sort_order 非空条目），
    // 以 [新条目, ...组内原序] 整组重写排序位，让新建条目维持「新的在最上」直觉；
    // 组内全部未排序则不用管，创建时间倒序天然置顶。批量创建（序号拆分）并发补值
    // 出现的次序抖动与原有「新条目置顶、组内倒序」默认行为一致。
    // 置顶条目经 groupOf 独立成「置顶」组，不会出现在日期组的 peers 里——
    // 新建（未置顶）条目的补位永远排不到置顶条目上面。
    if (isTauri() && t.parent_id == null) {
      const now = new Date()
      const group = groupOf(t, now)
      const peers = state.todos
        .filter((x) => x.parent_id == null && x.id !== t.id && groupOf(x, now) === group)
        .sort(compareByOrder)
      if (peers.some((x) => x.sort_order != null)) {
        void assignTodoOrder([t.id, ...peers.map((x) => x.id)])
      }
    }
    return t
  }

  async function toggleTodo(id: number) {
    const i = state.todos.findIndex((t) => t.id === id)
    if (i < 0) return null
    if (isTauri()) {
      const updated = await tauriApi.toggleTodo(id)
      state.todos[i] = updated
      return updated
    }
    const cur = state.todos[i]
    const flipped = {
      ...cur,
      done: !cur.done,
      completed_at: cur.done ? null : new Date().toISOString(),
      updated_at: new Date().toISOString(),
    }
    state.todos[i] = flipped
    return flipped
  }

  /** 行内改名（priority 已退役 v0.9.14：圆点改象限走 setTodoQuadrant，无自动置顶联动） */
  async function updateTodo(id: number, title: string) {
    const i = state.todos.findIndex((t) => t.id === id)
    if (i < 0) return null
    if (isTauri()) {
      const updated = await tauriApi.updateTodo(id, title)
      state.todos[i] = updated
      return updated
    }
    const updated = { ...state.todos[i], title, updated_at: new Date().toISOString() }
    state.todos[i] = updated
    return updated
  }

  /** 四象限归置（1=重要紧急 / 2=重要不紧急 / 3=不重要紧急 / 4=不重要不紧急）：
   *  圆点点击循环 / 象限拖拽共用这一个写入口；与置顶、priority 均无联动 */
  async function setTodoQuadrant(id: number, quadrant: number) {
    const i = state.todos.findIndex((t) => t.id === id)
    if (i < 0) return null
    if (isTauri()) {
      const updated = await tauriApi.setTodoQuadrant(id, quadrant)
      state.todos[i] = updated
      return updated
    }
    const updated = { ...state.todos[i], quadrant, updated_at: new Date().toISOString() }
    state.todos[i] = updated
    return updated
  }

  async function deleteTodo(id: number) {
    // 级联子 id 先记下来：过滤后查不回（.trash 收走的是父 + 全部子的桶，清理要对齐）
    const kidIds = state.todos.filter((t) => t.parent_id === id).map((t) => t.id)
    if (isTauri()) await tauriApi.deleteTodo(id)
    // 后端级联删除子待办，这里同步移出本地状态（附件目录由后端移入 .trash，撤销走 restoreTodoAttachments）
    state.todos = state.todos.filter((t) => t.id !== id && t.parent_id !== id)
    // 本地附件映射同步清掉父与子的桶（删除会打 self-write 回声标记，todos-changed 刷新被抑制，
    // 这里的手动清理是唯一路径；撤销恢复由 restoreTodo 借快照重建）
    delete state.todoAttachments[id]
    for (const kid of kidIds) delete state.todoAttachments[kid]
  }

  /** 设置截止/提醒时刻（毫秒时间戳；null 即清除） */
  async function scheduleTodo(id: number, dueAt: number | null, remindAt: number | null) {
    const i = state.todos.findIndex((t) => t.id === id)
    if (i < 0) return null
    if (isTauri()) {
      const updated = await tauriApi.scheduleTodo(id, dueAt, remindAt)
      state.todos[i] = updated
      return updated
    }
    // 截止日期决定分组归属，换组后原手动顺序失效，同步清空排序位
    const updated = { ...state.todos[i], due_at: dueAt, remind_at: remindAt, remind_fired: false, sort_order: null, updated_at: new Date().toISOString() }
    state.todos[i] = updated
    return updated
  }

  /** 设置提醒通知方式（both/popup/sound/none）：不动提醒时刻、不重新武装已触发的提醒 */
  async function setTodoNotifyMode(id: number, mode: string) {
    const i = state.todos.findIndex((t) => t.id === id)
    if (i < 0) return null
    if (isTauri()) {
      const updated = await tauriApi.setTodoNotifyMode(id, mode)
      state.todos[i] = updated
      return updated
    }
    const updated = { ...state.todos[i], remind_notify_mode: mode, updated_at: new Date().toISOString() }
    state.todos[i] = updated
    return updated
  }

  /** 按传入顺序写入手动排序位：本地乐观更新 + 后端持久化（ids[i] → sort_order i+1） */
  async function assignTodoOrder(ids: number[]) {
    const rank = new Map(ids.map((id, i) => [id, i + 1]))
    state.todos = state.todos.map((t) => {
      const r = rank.get(t.id)
      return r == null ? t : { ...t, sort_order: r }
    })
    if (isTauri()) await tauriApi.reorderTodoOrders(ids)
  }

  /** 拖拽排序落库：前端按分组计算完整顺序后调用 */
  function reorderTodos(ids: number[]) {
    return assignTodoOrder(ids)
  }

  /**
   * 跨父拖拽落库：把子待办改挂到另一个顶级父待办，并按 `orderedIds` 重写目标父下的子项排序。
   * 本地乐观更新（改 parent_id + 目标父下 sort_order），后端失败则整批回滚并抛出，由调用方提示。
   */
  async function moveTodoChild(id: number, newParentId: number, orderedIds: number[]) {
    const snapshot = state.todos.map((t) => ({
      id: t.id,
      parent_id: t.parent_id,
      sort_order: t.sort_order,
    }))
    const rank = new Map(orderedIds.map((x, i) => [x, i + 1]))
    state.todos = state.todos.map((t) => {
      if (t.id === id) return { ...t, parent_id: newParentId }
      const r = rank.get(t.id)
      return r == null ? t : { ...t, sort_order: r }
    })
    if (!isTauri()) return
    try {
      await tauriApi.moveTodoChild(id, newParentId, orderedIds)
    } catch (e) {
      const byId = new Map(snapshot.map((s) => [s.id, s]))
      state.todos = state.todos.map((t) => {
        const s = byId.get(t.id)
        return s ? { ...t, parent_id: s.parent_id, sort_order: s.sort_order } : t
      })
      throw e
    }
  }

  /**
   * 子待办升回顶级（拖到列表空白处）：parent_id 与 sort_order 一并清空（落回分组默认排序）。
   * 本地乐观更新 + 失败回滚，同 moveTodoChild。
   */
  async function detachTodoChild(id: number) {
    const snapshot = state.todos.map((t) => ({
      id: t.id,
      parent_id: t.parent_id,
      sort_order: t.sort_order,
    }))
    state.todos = state.todos.map((t) =>
      t.id === id ? { ...t, parent_id: null, sort_order: null } : t,
    )
    if (!isTauri()) return
    try {
      await tauriApi.detachTodoChild(id)
    } catch (e) {
      const byId = new Map(snapshot.map((s) => [s.id, s]))
      state.todos = state.todos.map((t) => {
        const s = byId.get(t.id)
        return s ? { ...t, parent_id: s.parent_id, sort_order: s.sort_order } : t
      })
      throw e
    }
  }

  /** 待办浮窗等外部修改后刷新列表（附件清单随列表一次拉齐建映射） */
  async function refreshTodos() {
    if (!isTauri()) return
    state.todos = await tauriApi.listTodos()
    await refreshTodoAttachments()
  }

  /** 重建 todoId → 附件[] 映射（exists 由后端现查） */
  async function refreshTodoAttachments() {
    if (!isTauri()) return
    const map: Record<number, TodoAttachment[]> = {}
    for (const att of await tauriApi.listAllTodoAttachments()) {
      ;(map[att.todo_id] ??= []).push(att)
    }
    state.todoAttachments = map
  }

  // ---- 待办附件（图片收编 / 文件引用；行内与弹窗共用，落库即回填本地映射） ----

  function pushTodoAttachment(att: TodoAttachment) {
    const list = state.todoAttachments[att.todo_id] ?? []
    state.todoAttachments[att.todo_id] = [...list, att]
  }

  /** 从磁盘选图导入（收编进桶，同待办内同内容按哈希去重） */
  async function importTodoImageFile(todoId: number, path: string) {
    const att = await tauriApi.importTodoImageFile(todoId, path)
    pushTodoAttachment(att)
    return att
  }

  /** 粘贴 / 拖入的图片 Blob（base64）导入 */
  async function addTodoImageData(todoId: number, dataB64: string, ext: string) {
    const att = await tauriApi.addTodoImageData(todoId, dataB64, ext)
    pushTodoAttachment(att)
    return att
  }

  /** 文件按原路径引用附加（不复制副本；源文件移动/删除后由 exists 标记失效） */
  async function attachTodoFile(todoId: number, path: string) {
    const att = await tauriApi.attachTodoFile(todoId, path)
    pushTodoAttachment(att)
    return att
  }

  async function removeTodoAttachment(attachmentId: number) {
    await tauriApi.removeTodoAttachment(attachmentId)
    for (const key of Object.keys(state.todoAttachments)) {
      const tid = Number(key)
      const list = state.todoAttachments[tid]
      if (list?.some((a) => a.id === attachmentId)) {
        state.todoAttachments[tid] = list.filter((a) => a.id !== attachmentId)
      }
    }
  }

  // ---- 待办升级：描述 / 置顶 / 周期 / 标签 ----

  function replaceTodo(updated: Todo) {
    const i = state.todos.findIndex((t) => t.id === updated.id)
    if (i >= 0) state.todos[i] = updated
    return updated
  }

  /** 设置描述（轻量 Markdown） */
  async function setTodoDescription(id: number, description: string) {
    if (!isTauri()) {
      const cur = state.todos.find((t) => t.id === id)
      return cur ? replaceTodo({ ...cur, description }) : null
    }
    return replaceTodo(await tauriApi.setTodoDescription(id, description))
  }

  /** 置顶开关：置顶条目脱离日期分组，固定排在列表最顶部「置顶」区 */
  async function setTodoPinned(id: number, pinned: boolean) {
    if (!isTauri()) {
      const cur = state.todos.find((t) => t.id === id)
      return cur ? replaceTodo({ ...cur, pinned }) : null
    }
    return replaceTodo(await tauriApi.setTodoPinned(id, pinned))
  }

  /** 写入周期规则（规则由 Rust 侧唯一实现，这里只落库） */
  async function setTodoRepeat(id: number, rule: RepeatRuleInput) {
    if (!isTauri()) {
      const cur = state.todos.find((t) => t.id === id)
      return cur
        ? replaceTodo({
            ...cur,
            repeat_mode: rule.mode,
            repeat_every: rule.every,
            repeat_unit: rule.unit,
            repeat_weekdays: rule.weekdays,
            repeat_month_day: rule.month_day,
            repeat_month_nth: rule.month_nth,
            repeat_end_mode: rule.end_mode,
            repeat_end_at: rule.end_at,
            repeat_count: rule.count,
          })
        : null
    }
    return replaceTodo(await tauriApi.setTodoRepeat(id, rule))
  }

  /** 周期待办「完成本轮」：日期滚到下一轮（子待办由后端复位） */
  async function completeTodoRecurring(id: number) {
    if (!isTauri()) return null
    const updated = replaceTodo(await tauriApi.completeTodoRecurring(id))
    // 后端把子待办复位为未完成，本地同步（避免子项仍显示勾选）
    for (const k of state.todos.filter((t) => t.parent_id === id && t.done)) {
      k.done = false
      k.completed_at = null
    }
    return updated
  }

  /** 撤销「完成本轮」：日期滚回上一轮 */
  async function undoTodoRecurring(id: number) {
    if (!isTauri()) return null
    return replaceTodo(await tauriApi.undoTodoRecurring(id))
  }

  /** 展开区间内的周期待办虚拟实例（日历渲染用；规则在 Rust 侧） */
  async function expandTodoOccurrences(fromMs: number, toMs: number): Promise<TodoOccurrence[]> {
    if (!isTauri()) return []
    return tauriApi.expandTodoOccurrences(fromMs, toMs)
  }

  /** 待办标签定义 + 关联（外部改动后也可手动刷新） */
  async function refreshTodoTags() {
    if (!isTauri()) return
    const [tags, links] = await Promise.all([
      tauriApi.listTodoTags().catch(() => [] as TodoTag[]),
      tauriApi.listTodoTagLinks().catch(() => [] as TodoTagLink[]),
    ])
    state.todoTags = tags
    state.todoTagLinks = links
  }

  async function createTodoTag(name: string, color = '') {
    if (!isTauri()) {
      const tag: TodoTag = {
        id: Date.now(),
        name,
        color,
        sort_order: state.todoTags.length,
        created_at: new Date().toISOString(),
      }
      state.todoTags.push(tag)
      return tag
    }
    const tag = await tauriApi.createTodoTag(name, color)
    await refreshTodoTags()
    return tag
  }

  async function updateTodoTag(id: number, name: string, color = '') {
    if (!isTauri()) {
      const i = state.todoTags.findIndex((t) => t.id === id)
      if (i >= 0) state.todoTags[i] = { ...state.todoTags[i], name, color }
      return
    }
    await tauriApi.updateTodoTag(id, name, color)
    await refreshTodoTags()
  }

  async function deleteTodoTag(id: number) {
    if (!isTauri()) {
      state.todoTags = state.todoTags.filter((t) => t.id !== id)
      state.todoTagLinks = state.todoTagLinks.filter((l) => l.tag_id !== id)
      return
    }
    await tauriApi.deleteTodoTag(id)
    await refreshTodoTags()
  }

  /** 全量设置某条待办的标签 */
  async function setTodoTags(id: number, tagIds: number[]) {
    if (!isTauri()) {
      state.todoTagLinks = [
        ...state.todoTagLinks.filter((l) => l.todo_id !== id),
        ...tagIds.map((tag_id) => ({ todo_id: id, tag_id })),
      ]
      return
    }
    await tauriApi.setTodoTags(id, tagIds)
    state.todoTagLinks = [
      ...state.todoTagLinks.filter((l) => l.todo_id !== id),
      ...tagIds.map((tag_id) => ({ todo_id: id, tag_id })),
    ]
  }

  /** 某条待办的标签 id 列表 */
  function todoTagIds(id: number): number[] {
    return state.todoTagLinks.filter((l) => l.todo_id === id).map((l) => l.tag_id)
  }

  // ---- 便签 ----
  async function saveSticky(slot: number, content: string) {
    if (!isTauri()) {
      const existing = state.stickies.find((s) => s.slot === slot)
      if (existing) {
        existing.content = content
        existing.updated_at = new Date().toISOString()
        return existing
      }
      const created: Sticky = {
        id: Date.now(),
        slot,
        content,
        created_at: new Date().toISOString(),
        updated_at: new Date().toISOString(),
      }
      state.stickies.push(created)
      return created
    }
    const s = await tauriApi.saveSticky(slot, content)
    const i = state.stickies.findIndex((x) => x.slot === s.slot)
    if (i >= 0) state.stickies[i] = s
    else state.stickies.push(s)
    return s
  }

  // ---- 便签脱离浮窗 ----
  /** 脱离：复制内容到浮窗并清空原卡；该卡已有浮窗则聚焦 */
  async function detachSticky(slot: number) {
    const d = await tauriApi.detachSticky(slot)
    const i = state.detached.findIndex((x) => x.slot === slot)
    if (i >= 0) state.detached[i] = d
    else state.detached.push(d)
    // 原卡已被清空，同步本地状态
    const si = state.stickies.findIndex((x) => x.slot === slot)
    if (si >= 0) state.stickies[si].content = ''
    return d
  }

  async function focusDetachedSticky(slot: number) {
    if (!isTauri()) return false
    const ok = await tauriApi.focusDetachedSticky(slot)
    // 聚焦失败 = 后端已无该浮窗（空内容关闭浮窗时记录即被删除）：
    // 清掉本地幻影记录，让便签卡的「脱离」按钮从「已脱离」恢复为可脱离
    if (!ok) state.detached = state.detached.filter((x) => x.slot !== slot)
    return ok
  }

  /** 浮窗输入保存（600ms 防抖由浮窗组件处理） */
  async function saveDetachedSticky(slot: number, content: string) {
    if (!isTauri()) return
    await tauriApi.saveDetachedSticky(slot, content)
  }

  async function toggleDetachedStickyPin(slot: number, value: boolean) {
    if (!isTauri()) return
    await tauriApi.toggleDetachedStickyPin(slot, value)
    const d = state.detached.find((x) => x.slot === slot)
    if (d) d.always_on_top = value
  }

  /** 还原到主面板：返回写入的槽位 */
  async function restoreDetachedSticky(slot: number) {
    const target = await tauriApi.restoreDetachedSticky(slot)
    state.detached = state.detached.filter((x) => x.slot !== slot)
    return target
  }

  /** 删除浮窗便签 */
  async function deleteDetachedSticky(slot: number) {
    if (isTauri()) await tauriApi.deleteDetachedSticky(slot)
    state.detached = state.detached.filter((x) => x.slot !== slot)
  }

  /** 收到后端 stickies-changed 事件时刷新（还原/删除后主窗口同步） */
  async function refreshStickies() {
    if (!isTauri()) return
    const [stickies, detached] = await Promise.all([
      tauriApi.listStickies(),
      tauriApi.getDetachedStickies().catch(() => [] as DetachedSticky[]),
    ])
    state.stickies = stickies
    state.detached = detached
  }

  // ---- 倒计时 ----
  function upsertCountdown(updated: Countdown) {
    const idx = state.countdowns.findIndex((x) => x.id === updated.id)
    if (idx >= 0) state.countdowns[idx] = updated
    else state.countdowns.push(updated)
  }

  async function addCountdown(payload: {
    name: string
    repeatMode: string
    endAt: number
    totalMs: number
    intervalMinutes?: number | null
  }) {
    const c = isTauri()
      ? await tauriApi.createCountdown(payload)
      : ({
          id: Date.now(),
          name: payload.name,
          repeat_mode: payload.repeatMode,
          end_at: payload.endAt,
          total_ms: payload.totalMs,
          interval_minutes: payload.intervalMinutes ?? null,
          paused: false,
          paused_remaining_ms: null,
          finished: false,
          floated: false,
          float_x: null,
          float_y: null,
          created_at: new Date().toISOString(),
          updated_at: new Date().toISOString(),
        } as Countdown)
    upsertCountdown(c)
    return c
  }

  async function editCountdown(payload: {
    id: number
    name: string
    repeatMode: string
    endAt: number
    totalMs: number
    intervalMinutes?: number | null
  }) {
    const c = isTauri()
      ? await tauriApi.updateCountdown(payload)
      : ({
          ...(state.countdowns.find((x) => x.id === payload.id) ?? ({} as Countdown)),
          ...payload,
          repeat_mode: payload.repeatMode,
          end_at: payload.endAt,
          total_ms: payload.totalMs,
          interval_minutes: payload.intervalMinutes ?? null,
          paused: false,
          paused_remaining_ms: null,
          updated_at: new Date().toISOString(),
        } as Countdown)
    upsertCountdown(c)
    return c
  }

  async function removeCountdown(id: number) {
    if (isTauri()) await tauriApi.deleteCountdown(id)
    state.countdowns = state.countdowns.filter((x) => x.id !== id)
  }

  async function toggleCountdownPause(id: number) {
    if (!isTauri()) return null
    const cur = state.countdowns.find((x) => x.id === id)
    const c = cur?.paused
      ? await tauriApi.resumeCountdown(id)
      : await tauriApi.pauseCountdown(id)
    upsertCountdown(c)
    return c
  }

  async function floatCountdown(id: number) {
    if (!isTauri()) return null
    const c = await tauriApi.floatCountdown(id)
    upsertCountdown(c)
    return c
  }

  async function unfloatCountdown(id: number) {
    if (!isTauri()) return null
    const c = await tauriApi.unfloatCountdown(id)
    upsertCountdown(c)
    return c
  }

  async function refreshCountdowns() {
    if (!isTauri()) return
    state.countdowns = await tauriApi.listCountdowns()
  }

  // ---- 标签 ----
  async function createTag(name: string) {
    const t = isTauri()
      ? await tauriApi.createTag(name)
      : { id: Date.now(), name, created_at: new Date().toISOString(), builtin: false }
    if (!state.tags.some((x) => x.id === t.id)) state.tags.push(t)
    return t
  }

  // ---- 笔记-标签关联 ----
  // 关联行已改为响应式存 state.noteTagRows（refreshNoteTagRows），NoteFolderTree 的标签筛选
  // 随之重算——修缺陷④「新建标签后筛选不刷新」（旧 onMounted 一次性建映射已删）

  // ---- 配置 ----
  async function setThemeMode(mode: 'light' | 'dark' | 'system') {
    state.config.theme_mode = mode
    if (!isTauri()) return
    await tauriApi.saveConfig(state.config)
  }

  async function setThemePreset(preset: string) {
    state.config.theme_preset = preset
    if (!isTauri()) return
    await tauriApi.saveConfig(state.config)
  }

  async function setAccentColor(hex: string | null) {
    state.config.accent_color = hex
    if (!isTauri()) return
    await tauriApi.saveConfig(state.config)
  }

  async function setWallpaper(path: string) {
    state.config.wallpaper_path = path
    if (!isTauri()) return
    await tauriApi.saveConfig(state.config)
  }

  async function setWallpaperBlur(value: boolean) {
    state.config.wallpaper_blur = value
    if (!isTauri()) return
    await tauriApi.saveConfig(state.config)
  }

  async function setWallpaperVeil(value: number) {
    state.config.wallpaper_veil = value
    if (!isTauri()) return
    await tauriApi.saveConfig(state.config)
  }

  async function setWallpaperImmersive(value: boolean) {
    state.config.wallpaper_immersive = value
    if (!isTauri()) return
    await tauriApi.saveConfig(state.config)
  }

  async function setGlassOpacity(value: number) {
    state.config.glass_opacity = value
    if (!isTauri()) return
    await tauriApi.saveConfig(state.config)
  }

  /** 工作台外框圆角（设置 → 外观）：主窗四角 12px 圆角 / 直角 */
  async function setWorkbenchRounded(value: boolean) {
    state.config.workbench_rounded = value
    if (!isTauri()) return
    await tauriApi.saveConfig(state.config)
  }

  /** 标题栏小部件边框（扩展推上标题栏的小部件，默认带玻璃底座；关掉内容直接浮在标题栏上） */
  async function setTitlebarWidgetBorder(value: boolean) {
    state.config.titlebar_widget_border = value
    if (!isTauri()) return
    await tauriApi.saveConfig(state.config)
  }

  /** 标题栏小部件显示位（left/center/right，缺省居中）：设置 → 外观「标题栏小部件」调整 */
  function setTitlebarWidgetSlot(id: string, pos: string) {
    state.config.titlebar_widget_positions = { ...state.config.titlebar_widget_positions, [id]: pos }
    if (!isTauri()) return
    void tauriApi.saveConfig(state.config)
  }

  /** 批量覆盖位置映射（卸载后清理残留 id 用，与 setExtensionKeepAliveBulk 同口径） */
  function setTitlebarWidgetSlotsBulk(map: Record<string, string>) {
    state.config.titlebar_widget_positions = { ...map }
    if (isTauri()) void tauriApi.saveConfig(state.config)
  }

  async function setAlwaysOnTop(value: boolean) {
    state.config.window.always_on_top = value
    if (!isTauri()) return
    await tauriApi.setAlwaysOnTopConfig(value)
    await tauriApi.setWindowAlwaysOnTop(value)
  }

  async function setGlobalShortcut(value: string) {
    state.config.global_shortcut = value
    if (!isTauri()) return value
    const saved = await tauriApi.setGlobalShortcut(value)
    state.config.global_shortcut = saved
    return saved
  }

  async function setSearchShortcut(value: string) {
    state.config.search_shortcut = value
    if (!isTauri()) return value
    const saved = await tauriApi.setSearchShortcut(value)
    state.config.search_shortcut = saved
    return saved
  }

  async function setChatShortcut(value: string) {
    state.config.chat_shortcut = value
    if (!isTauri()) return value
    const saved = await tauriApi.setChatShortcut(value)
    state.config.chat_shortcut = saved
    return saved
  }

  async function setNotesShortcut(value: string) {
    state.config.notes_shortcut = value
    if (!isTauri()) return value
    const saved = await tauriApi.setNotesShortcut(value)
    state.config.notes_shortcut = saved
    return saved
  }

  async function setShotShortcut(value: string) {
    state.config.shot_shortcut = value
    if (!isTauri()) return value
    const saved = await tauriApi.setShotShortcut(value)
    state.config.shot_shortcut = saved
    return saved
  }

  /** GIF 保存目录（空 = 默认 数据根\captures）；整体 saveConfig 落盘 */
  async function setRecorderSaveDir(value: string) {
    state.config.recorder_save_dir = value
    if (!isTauri()) return
    await tauriApi.saveConfig(state.config)
  }

  /** GIF 录制默认帧率（1-60，选区层不再逐次选择）；整体 saveConfig 落盘 */
  async function setRecorderFps(value: number) {
    state.config.recorder_fps = Math.min(60, Math.max(1, Math.round(value) || 20))
    if (!isTauri()) return
    await tauriApi.saveConfig(state.config)
  }

  /** 启用/禁用某个全局快捷键：禁用 = 后端注销热键但保留键值（重开即恢复），失败回滚内存状态 */
  async function setShortcutEnabled(
    kind: 'main' | 'clipboard' | 'search' | 'chat' | 'notes' | 'shot',
    enabled: boolean,
  ) {
    const key = (
      {
        main: 'global_shortcut_enabled',
        clipboard: 'clipboard_shortcut_enabled',
        search: 'search_shortcut_enabled',
        chat: 'chat_shortcut_enabled',
        notes: 'notes_shortcut_enabled',
        shot: 'shot_shortcut_enabled',
      } as const
    )[kind]
    const prev = state.config[key]
    state.config[key] = enabled
    if (!isTauri()) return
    try {
      await tauriApi.setShortcutEnabled(kind, enabled)
    } catch (e) {
      state.config[key] = prev
      throw e
    }
  }

  /** 主页面「中上区块」显示内容：token/notes/todo/resources/countdown */
  async function setDashboardMidContent(value: string) {
    state.config.dashboard_mid_content = value
    if (!isTauri()) return
    await tauriApi.saveConfig(state.config)
  }

  /** 工作台自定义布局（placements JSON 数组字符串，经 config.json 落盘） */
  async function setDashboardLayout(value: string) {
    state.config.dashboard_layout = value
    if (!isTauri()) return
    await tauriApi.saveConfig(state.config)
  }

  /** 用户保存的默认布局快照（「存为默认布局」写入，「恢复默认布局」读取） */
  async function setDashboardDefaultLayout(value: string) {
    state.config.dashboard_default_layout = value
    if (!isTauri()) return
    await tauriApi.saveConfig(state.config)
  }

  /** 「系统资源」卡片显示的指标 id 列表（空 = 未自定义，卡片回退内置默认；入口在布局编辑器） */
  async function setSysMonitorMetrics(value: string[]) {
    state.config.sys_monitor_metrics = value
    if (!isTauri()) return
    await tauriApi.saveConfig(state.config)
  }

  /** 用户保存的工作台布局方案（最多 3 个；保存整份配置以保持与其它设置一致） */
  async function setDashboardLayoutPresets(value: DashboardLayoutPreset[]) {
    state.config.dashboard_layout_presets = value.slice(0, 3)
    if (!isTauri()) return
    await tauriApi.saveConfig(state.config)
  }

  /** 倒计时到点提示音开关 */
  async function setCountdownSound(value: boolean) {
    state.config.countdown_sound = value
    if (!isTauri()) return
    await tauriApi.saveConfig(state.config)
  }

  /** 右下角通知弹窗驻留时长（毫秒，1–60 秒；通知窗按后端下发的值倒计时） */
  async function setNoticeDuration(value: number) {
    state.config.notice_duration_ms = Math.min(60000, Math.max(1000, Math.round(value)))
    if (!isTauri()) return
    await tauriApi.saveConfig(state.config)
  }

  /** 侧边栏展开/收缩功能开关 */
  async function setSidebarToggle(value: boolean) {
    state.config.sidebar_toggle = value
    if (!isTauri()) return
    await tauriApi.saveConfig(state.config)
  }

  /** 侧边栏展开态宽度（px）：钳到 200–360，与设置面板滑块的取值范围同一份口径 */
  async function setSidebarWidth(value: number) {
    const clamped = Math.min(360, Math.max(200, Math.round(value)))
    if (state.config.sidebar_width === clamped) return
    state.config.sidebar_width = clamped
    if (!isTauri()) return
    await tauriApi.saveConfig(state.config)
  }

  /** 时钟卡片语录（空串时 ClockCard 回退默认句子） */
  async function setClockQuote(value: string) {
    state.config.clock_quote = value
    if (!isTauri()) return
    await tauriApi.saveConfig(state.config)
  }

  /** AI 模型配置同步进内存快照：save_chat_models 后调用，防止后续 saveConfig 用旧快照覆盖 */
  function setChatModels(models: ChatModelConfig[]) {
    state.config.chat_models = models
  }

  /** AI 助手权限与个性化（#t47）：默认权限档 / 完全权限档危险操作提示 / 关于我 / 扩展工具总开关。
   *  只写传入的字段，一次落盘；后端 send_agent_message 未带快捷档时读这些值 */
  async function setAgentSettings(patch: {
    agent_permission_mode?: string
    agent_about_me?: string
    agent_prompt_on_dangerous?: boolean
    agent_ext_tools_enabled?: boolean
    agent_compact_threshold_chars?: number
    agent_compact_keep_turns?: number
    agent_turn_budget_enabled?: boolean
    agent_turn_timeout_secs?: number
    agent_turn_token_budget?: number
  }) {
    if (patch.agent_permission_mode !== undefined) state.config.agent_permission_mode = patch.agent_permission_mode
    if (patch.agent_about_me !== undefined) state.config.agent_about_me = patch.agent_about_me
    if (patch.agent_prompt_on_dangerous !== undefined)
      state.config.agent_prompt_on_dangerous = patch.agent_prompt_on_dangerous
    if (patch.agent_ext_tools_enabled !== undefined)
      state.config.agent_ext_tools_enabled = patch.agent_ext_tools_enabled
    if (patch.agent_compact_threshold_chars !== undefined)
      state.config.agent_compact_threshold_chars = patch.agent_compact_threshold_chars
    if (patch.agent_compact_keep_turns !== undefined)
      state.config.agent_compact_keep_turns = patch.agent_compact_keep_turns
    if (patch.agent_turn_budget_enabled !== undefined)
      state.config.agent_turn_budget_enabled = patch.agent_turn_budget_enabled
    if (patch.agent_turn_timeout_secs !== undefined)
      state.config.agent_turn_timeout_secs = patch.agent_turn_timeout_secs
    if (patch.agent_turn_token_budget !== undefined)
      state.config.agent_turn_token_budget = patch.agent_turn_token_budget
    if (!isTauri()) return
    await tauriApi.saveConfig(state.config)
  }

  /** AI 对话面板透明度（0.5–1.0） */
  async function setChatPanelOpacity(value: number) {
    state.config.chat_panel_opacity = Math.min(1, Math.max(0.5, value))
    if (!isTauri()) return
    await tauriApi.saveConfig(state.config)
  }

  /** AI 对话面板方位：left / right / top / bottom */
  async function setChatPanelSide(value: 'left' | 'right' | 'top' | 'bottom') {
    state.config.chat_panel_side = value
    if (!isTauri()) return
    await tauriApi.setChatPanelSide(value)
    await tauriApi.saveConfig(state.config)
  }

  /** 仅刷新配置（AI 对话独立窗唤起用）：get_initial_data 会全量拉业务数据，独立窗只要 config */
  async function refreshConfig() {
    if (!isTauri()) return
    state.config = await tauriApi.getUiConfig()
  }

  /** AI 对话形态：独立窗口 / 主窗内嵌抽屉（互斥）。走专用命令——后端据此建窗/隐窗；
   *  失败时回滚本地状态再抛出，避免「界面已切换、后端没落盘」的漂移（同 togglePin 口径） */
  async function setChatWindowMode(value: boolean) {
    const prev = state.config.chat_window_mode
    state.config.chat_window_mode = value
    if (!isTauri()) return
    try {
      await tauriApi.chatWindowSaveMode(value)
    } catch (e) {
      state.config.chat_window_mode = prev
      throw e
    }
  }

  /** 字号缩放钳制到 0.85–1.30，保留 2 位小数 */
  function clampFontScale(value: number) {
    return Math.round(Math.min(1.3, Math.max(0.85, value)) * 100) / 100
  }

  /** 全局字体缩放（0.85–1.30） */
  async function setFontScale(value: number) {
    state.config.font_scale = clampFontScale(value)
    if (!isTauri()) return
    await tauriApi.saveConfig(state.config)
  }

  /** 单模块字体缩放：sticky / notes / prompt / todo */
  async function setModuleFontScale(
    module: 'sticky' | 'notes' | 'prompt' | 'todo',
    value: number,
  ) {
    const key = `font_${module}` as 'font_sticky' | 'font_notes' | 'font_prompt' | 'font_todo'
    state.config[key] = clampFontScale(value)
    if (!isTauri()) return
    await tauriApi.saveConfig(state.config)
  }

  /** 速记编辑器模式（实时预览 / 分屏预览 / 源码），按用户记住 */
  async function setNoteEditorMode(value: string) {
    const mode = normalizeNoteEditorMode(value)
    if (state.config.note_editor_mode === mode) return
    state.config.note_editor_mode = mode
    if (!isTauri()) return
    await tauriApi.saveConfig(state.config)
  }

  /** 速记回收站保留天数（0 = 永久保留）。落盘后触发一次清理（命令读同一配置） */
  async function setNoteTrashRetention(days: number) {
    state.config.note_trash_retention_days = days
    if (!isTauri()) return
    await tauriApi.saveConfig(state.config)
    return tauriApi.purgeExpiredNotes()
  }

  /** service 扩展运行时策略：auto（自动检测）/ builtin（始终内置）/ system（始终系统） */
  async function setRuntimeStrategy(value: 'auto' | 'builtin' | 'system') {
    state.config.runtime_strategy = value
    if (!isTauri()) return
    await tauriApi.saveConfig(state.config)
  }

  /** 全局自动信任 service 扩展：新装/更新版本无需逐个「去授权」即可运行本地后端。
   *  单独关掉某扩展后端的选择仍优先于本开关（后端 permission_granted 判定） */
  async function setServiceAutoTrust(enabled: boolean) {
    state.config.service_auto_trust = enabled
    if (!isTauri()) return
    await tauriApi.saveConfig(state.config)
  }

  /** 固定/取消固定扩展到左侧栏：点击侧栏菜单即在主区打开对应扩展（view 形态） */
  function setSidebarExtension(id: string, pinned: boolean) {
    const cur = state.config.sidebar_extensions ?? []
    state.config.sidebar_extensions = pinned
      ? cur.includes(id)
        ? cur
        : [...cur, id]
      : cur.filter((x) => x !== id)
    if (!isTauri()) return
    void tauriApi.saveConfig(state.config)
  }

  /** 批量覆盖侧栏固定扩展列表（卸载后清理残留 id 用） */
  function setSidebarExtensionBulk(ids: string[]) {
    state.config.sidebar_extensions = [...ids]
    if (isTauri()) void tauriApi.saveConfig(state.config)
  }

  /** 扩展默认打开方式：view / window / drawer（侧栏点击等入口按此打开） */
  function setExtensionOpenMode(id: string, mode: string) {
    const modes = state.config.extension_open_modes ?? {}
    state.config.extension_open_modes = { ...modes, [id]: mode }
    if (!isTauri()) return
    void tauriApi.saveConfig(state.config)
  }

  /** 扩展链接打开方式：inapp（应用内浏览器，默认）/ browser（系统默认浏览器） */
  function setExtensionLinkMode(id: string, mode: string) {
    const modes = state.config.extension_link_modes ?? {}
    state.config.extension_link_modes = { ...modes, [id]: mode }
    if (!isTauri()) return
    void tauriApi.saveConfig(state.config)
  }

  /** 扩展常驻后台：开启后该扩展的 view 实例切页不销毁（本会话首次打开起常驻，重启后不自动恢复）。
   *  上限校验在调用侧（需 toast 点名），store 只管改内存 + 落盘 */
  function setExtensionKeepAlive(id: string, on: boolean) {
    const cur = state.config.extension_keep_alive ?? []
    state.config.extension_keep_alive = on
      ? cur.includes(id)
        ? cur
        : [...cur, id]
      : cur.filter((x) => x !== id)
    if (!isTauri()) return
    void tauriApi.saveConfig(state.config)
  }

  /** 扩展随应用启动：常驻的加强项（语义上隐含常驻），应用启动后自动挂载常驻实例 */
  function setExtensionAutostart(id: string, on: boolean) {
    const cur = state.config.extension_autostart ?? []
    state.config.extension_autostart = on
      ? cur.includes(id)
        ? cur
        : [...cur, id]
      : cur.filter((x) => x !== id)
    if (!isTauri()) return
    void tauriApi.saveConfig(state.config)
  }

  /** 批量覆盖常驻/随启动列表（卸载后清理残留 id 用，与 setSidebarExtensionBulk 同口径） */
  function setExtensionKeepAliveBulk(keepAlive: string[], autostart: string[]) {
    state.config.extension_keep_alive = [...keepAlive]
    state.config.extension_autostart = [...autostart]
    if (isTauri()) void tauriApi.saveConfig(state.config)
  }

  /** 常驻扩展「在跑实例」清单（仅运行期，不落盘）：挂载/结束/剪枝时由主窗写，
   *  侧栏绿点与扩展中心「常驻」标签读它（反映实例真实在跑，而非配置开关） */
  function setKeepAliveRunning(ids: string[]) {
    state.keepAliveRunning = [...ids]
  }

  /** 扩展 AI 工具授权：该扩展声明的 agent.tools 是否进入 AI 助手的聚合清单（缺省允许） */
  function setExtensionAgentGrant(id: string, granted: boolean) {
    const grants = state.config.agent_ext_tool_grants ?? {}
    state.config.agent_ext_tool_grants = { ...grants, [id]: granted }
    if (!isTauri()) return
    void tauriApi.saveConfig(state.config)
  }

  /** 扩展中心列表点击行为：detail（默认，点行看详情）/ open（点行直接打开、右侧 ⋯ 看详情） */
  async function setExtensionRowClick(value: 'detail' | 'open') {
    state.config.extension_row_click = value
    if (!isTauri()) return
    await tauriApi.saveConfig(state.config)
  }

  // ---- 开机自启动（Windows 保留；macOS 已移除，设置页开关按 !IS_MAC 隐藏） ----
  /** 应用开机自启动开关，失败回滚内存状态 */
  async function setRunAtStartup(enabled: boolean) {
    const prevEnabled = state.config.run_at_startup
    state.config.run_at_startup = enabled
    if (!isTauri()) return
    try {
      await tauriApi.setRunAtStartup(enabled)
      await tauriApi.saveConfig(state.config)
    } catch (e) {
      state.config.run_at_startup = prevEnabled
      throw e
    }
  }

  // ---- 桌面悬浮球（ADR 0004）：开关/贴边隐藏/同显/按钮统一经 floating_ball_save_settings 落盘，
  // 不走 saveConfig（后端对悬浮球字段做磁盘合并保护，见 commands::save_config） ----
  async function setFloatingBallEnabled(value: boolean) {
    state.config.floating_ball_enabled = value
    if (!isTauri()) return
    await tauriApi.floatingBallSaveSettings(
      value,
      state.config.floating_ball_auto_hide,
      state.config.floating_ball_with_main,
      state.config.floating_ball_buttons,
      state.config.floating_ball_idle_spin,
    )
  }

  async function setFloatingBallAutoHide(value: boolean) {
    state.config.floating_ball_auto_hide = value
    if (!isTauri()) return
    await tauriApi.floatingBallSaveSettings(
      state.config.floating_ball_enabled,
      value,
      state.config.floating_ball_with_main,
      state.config.floating_ball_buttons,
      state.config.floating_ball_idle_spin,
    )
  }

  async function setFloatingBallWithMain(value: boolean) {
    state.config.floating_ball_with_main = value
    if (!isTauri()) return
    await tauriApi.floatingBallSaveSettings(
      state.config.floating_ball_enabled,
      state.config.floating_ball_auto_hide,
      value,
      state.config.floating_ball_buttons,
      state.config.floating_ball_idle_spin,
    )
  }

  async function setFloatingBallButtons(value: string[]) {
    // 去重 + 上限钳制，与后端 floating_ball::MAX_BUTTONS 对齐
    state.config.floating_ball_buttons = [...new Set(value)].slice(0, 8)
    if (!isTauri()) return
    await tauriApi.floatingBallSaveSettings(
      state.config.floating_ball_enabled,
      state.config.floating_ball_auto_hide,
      state.config.floating_ball_with_main,
      state.config.floating_ball_buttons,
      state.config.floating_ball_idle_spin,
    )
  }

  async function setFloatingBallIdleSpin(value: boolean) {
    state.config.floating_ball_idle_spin = value
    if (!isTauri()) return
    await tauriApi.floatingBallSaveSettings(
      state.config.floating_ball_enabled,
      state.config.floating_ball_auto_hide,
      state.config.floating_ball_with_main,
      state.config.floating_ball_buttons,
      value,
    )
  }

  // ---- 系统资源 ----
  async function refreshSystemInfo() {
    if (!isTauri()) return null
    state.systemInfo = await tauriApi.getSystemInfo()
    return state.systemInfo
  }

  // ---- 剪贴板历史 ----
  async function setClipboardShortcut(value: string) {
    state.config.clipboard_shortcut = value
    if (!isTauri()) return value
    const saved = await tauriApi.setClipboardShortcut(value)
    state.config.clipboard_shortcut = saved
    return saved
  }

  async function setClipboardPaused(value: boolean) {
    state.config.clipboard_paused = value
    if (!isTauri()) return
    await tauriApi.clipboardSetPaused(value)
    await tauriApi.saveConfig(state.config)
  }

  async function setClipboardRetention(maxItems: number, ttlDays: number) {
    // 与后端 set_clipboard_retention 的钳制范围对齐，避免 saveConfig 用未钳制值覆盖后端结果
    const clampedMax = Math.min(5000, Math.max(20, Math.round(maxItems)))
    const clampedTtl = Math.min(365, Math.max(1, Math.round(ttlDays)))
    state.config.clipboard_max_items = clampedMax
    state.config.clipboard_ttl_days = clampedTtl
    if (!isTauri()) return
    await tauriApi.setClipboardRetention(clampedMax, clampedTtl)
    await tauriApi.saveConfig(state.config)
  }

  async function setClipboardMediaEnabled(image: boolean, file: boolean) {
    state.config.clipboard_image_enabled = image
    state.config.clipboard_file_enabled = file
    if (!isTauri()) return
    await tauriApi.setClipboardMediaEnabled(image, file)
    await tauriApi.saveConfig(state.config)
  }

  // ---- 在线服务（天气 / 名言 / 连通性） ----
  let onlineTimer: ReturnType<typeof setInterval> | null = null
  let lastWeatherRefresh = 0
  let failStreak = 0

  /** 探测外网连通性并更新 state.online（滞回：连续 3 次失败才判离线，避免单次抖动） */
  async function checkOnline(): Promise<boolean> {
    if (!isTauri() || !state.config.online_enabled) return false
    try {
      const ok = await tauriApi.checkConnectivity()
      if (!state.config.online_enabled) return false
      if (ok) {
        failStreak = 0
        state.online = true
      } else {
        failStreak++
        if (failStreak >= 3) state.online = false
      }
      return state.online
    } catch {
      failStreak++
      if (failStreak >= 3) state.online = false
      return state.online
    }
  }

  /** 拉取天气：未开启联网 / 未配置城市 → 清空（天气卡隐藏）；网络失败保留旧值避免闪烁 */
  async function refreshWeather() {
    if (!isTauri()) return
    if (!state.config.online_enabled || !state.config.weather_lat || !state.config.weather_lng) {
      state.weather = null
      return
    }
    try {
      state.weather = await tauriApi.getWeather()
    } catch {
      // 网络失败：保留旧值，天气卡不因单次抖动闪烁
    }
  }

  /** 拉取名言（仅在线模式且开启联网时请求；失败静默，组件回退本地语料） */
  async function refreshQuote() {
    if (!isTauri()) return
    if (!state.config.online_enabled || state.config.quote_source !== 'online') return
    try {
      state.quote = await tauriApi.getQuote()
    } catch {
      // 静默：离线/失败时组件回退本地语料
    }
  }

  /** 联网功能总开关 */
  async function setOnlineEnabled(value: boolean) {
    state.config.online_enabled = value
    if (!isTauri()) return
    await tauriApi.saveConfig(state.config)
    if (!value) {
      state.online = false
      state.weather = null
      stopOnlineMonitor()
    } else {
      startOnlineMonitor()
    }
  }

  /** 隐藏窗口降低内存占用（webview_mem：隐藏 Low / 显示 Normal） */
  async function setWebviewMemLowOnHide(value: boolean) {
    state.config.webview_mem_low_on_hide = value
    if (!isTauri()) return
    await tauriApi.saveConfig(state.config)
  }

  /** 应用自动升级总开关 */
  async function setAutoUpdateEnabled(value: boolean) {
    state.config.auto_update_enabled = value
    if (!isTauri()) return
    await tauriApi.saveConfig(state.config)
  }

  /** 名言来源：online（在线 hitokoto）/ local（仅本地语料） */
  async function setQuoteSource(value: 'online' | 'local') {
    state.config.quote_source = value
    if (!isTauri()) return
    await tauriApi.saveConfig(state.config)
    if (value === 'online') await refreshQuote()
  }

  /** 手动配城市：后端 geocoding 解析经纬度并缓存，随后刷新天气 */
  async function setWeatherCity(city: string): Promise<GeoLocation> {
    const loc = isTauri()
      ? await tauriApi.setWeatherCity(city)
      : { name: city, lat: 0, lng: 0 }
    state.config.weather_city = loc.name
    state.config.weather_lat = loc.lat
    state.config.weather_lng = loc.lng
    await refreshWeather()
    return loc
  }

  /** IP 自动定位并缓存经纬度，随后刷新天气 */
  async function locateWeatherByIp(): Promise<GeoLocation> {
    const loc = await tauriApi.locateWeatherByIp()
    state.config.weather_city = loc.name
    state.config.weather_lat = loc.lat
    state.config.weather_lng = loc.lng
    await refreshWeather()
    return loc
  }

  /** 启动在线状态监听：立即探测 + 每 60s 探测 + 天气每 30 分钟刷新 */
  function startOnlineMonitor() {
    if (onlineTimer || !isTauri() || !state.config.online_enabled) return
    const tick = async () => {
      const prev = state.online
      const ok = await checkOnline()
      const now = Date.now()
      // 天气：首次或距上次刷新 ≥30 分钟
      if (ok && (state.weather === null || now - lastWeatherRefresh >= 30 * 60_000)) {
        lastWeatherRefresh = now
        await refreshWeather()
      }
      // 名言：首次上线 / 离线恢复在线时补拉
      if (ok && (state.quote === null || !prev)) {
        await refreshQuote()
      }
      if (!ok) {
        state.weather = null
      }
    }
    tick()
    onlineTimer = setInterval(tick, 60_000)
  }

  function stopOnlineMonitor() {
    if (onlineTimer) clearInterval(onlineTimer)
    onlineTimer = null
  }

  return {
    state: readonly(state),
    loadInitialData,
    loadSnippets,
    addSnippet,
    editSnippet,
    removeSnippet,
    toggleSnippetPin,
    recordSnippetCopy,
    togglePromptFloat,
    toggleTodoFloat,
    toggleFloatPin,
    addResource,
    editResource,
    removeResource,
    reorderResources,
    reorderResourcesVisible,
    setRecentManualOrder,
    resetRecentManualOrder,
    launchResource,
    launchResourceAsAdmin,
    revealResourceInExplorer,
    openResourceInBrowser,
    refreshSubcategories,
    refreshResources,
    subcategoriesOf,
    defaultSubcategoryName,
    addSubcategory,
    editSubcategory,
    removeSubcategory,
    reorderSubcategories,
    setDefaultSubcategory,
    refreshZones,
    addZone,
    editZone,
    removeZone,
    reorderZones,
    resizeZone,
    setSudaZoneSize,
    setZoneScale,
    setResourcesZone,
    reorderResourcesZoned,
    setSudaWebOpenMode,
    setNoteAiModel,
    setSyncAutoEnabled,
    openResourceInWindow,
    openWebPanel,
    sudaCustomConfigOf,
    saveSudaCustomModule,
    setSudaPanelToolbar,
    setSudaIconScale,
    addNote,
    addSheetNote,
    saveNote,
    removeNote,
    trashNote,
    restoreNote,
    purgeNote,
    loadTrashedNotes,
    refreshNotes,
    refreshNoteTagRows,
    createNoteFolder,
    saveDiaryEntry,
    renameNoteFolder,
    deleteNoteFolder,
    refreshNoteFolders,
    reorderNoteFolders,
    setNoteFolder,
    reorderNotes,
    setNoteIcon,
    purgeAllTrashedNotes,
    renameTag,
    deleteTag,
    searchAll,
    createTodo,
    toggleTodo,
    updateTodo,
    setTodoQuadrant,
    deleteTodo,
    scheduleTodo,
    setTodoNotifyMode,
    reorderTodos,
    moveTodoChild,
    detachTodoChild,
    refreshTodos,
    refreshTodoAttachments,
    importTodoImageFile,
    addTodoImageData,
    attachTodoFile,
    removeTodoAttachment,
    setTodoDescription,
    setTodoPinned,
    setTodoRepeat,
    completeTodoRecurring,
    undoTodoRecurring,
    expandTodoOccurrences,
    refreshTodoTags,
    createTodoTag,
    updateTodoTag,
    deleteTodoTag,
    setTodoTags,
    todoTagIds,
    saveSticky,
    detachSticky,
    focusDetachedSticky,
    saveDetachedSticky,
    toggleDetachedStickyPin,
    restoreDetachedSticky,
    deleteDetachedSticky,
    refreshStickies,
    addCountdown,
    editCountdown,
    removeCountdown,
    toggleCountdownPause,
    floatCountdown,
    unfloatCountdown,
    refreshCountdowns,
    createTag,
    setThemeMode,
    setThemePreset,
    setAccentColor,
    setWallpaper,
    setWallpaperBlur,
    setWallpaperVeil,
    setWallpaperImmersive,
    setGlassOpacity,
    setWorkbenchRounded,
    setTitlebarWidgetBorder,
    setTitlebarWidgetSlot,
    setTitlebarWidgetSlotsBulk,
    setSidebarToggle,
    setSidebarWidth,
    setAlwaysOnTop,
    setGlobalShortcut,
    setSearchShortcut,
    setChatShortcut,
    setNotesShortcut,
    setShotShortcut,
    setRecorderSaveDir,
    setRecorderFps,
    setShortcutEnabled,
    setDashboardMidContent,
    setDashboardLayout,
    setDashboardDefaultLayout,
    setSysMonitorMetrics,
    setDashboardLayoutPresets,
    setCountdownSound,
    setNoticeDuration,
    setClockQuote,
  setChatModels,
  setAgentSettings,
  setChatPanelOpacity,
  setChatPanelSide,
  setChatWindowMode,
  refreshConfig,
    setFontScale,
    setModuleFontScale,
    setNoteEditorMode,
    setNoteTrashRetention,
    setRuntimeStrategy,
    setServiceAutoTrust,
    setSidebarExtension,
    setSidebarExtensionBulk,
    setExtensionOpenMode,
    setExtensionLinkMode,
    setExtensionKeepAlive,
    setExtensionAutostart,
    setExtensionKeepAliveBulk,
    setKeepAliveRunning,
    setExtensionAgentGrant,
    setExtensionRowClick,
    setRunAtStartup,
    setFloatingBallEnabled,
    setFloatingBallAutoHide,
    setFloatingBallWithMain,
    setFloatingBallButtons,
    setFloatingBallIdleSpin,
    setClipboardShortcut,
    setClipboardPaused,
    setClipboardRetention,
    setClipboardMediaEnabled,
    refreshSystemInfo,
    checkOnline,
    refreshWeather,
    refreshQuote,
    setOnlineEnabled,
    setWebviewMemLowOnHide,
    setAutoUpdateEnabled,
    setQuoteSource,
    setWeatherCity,
    locateWeatherByIp,
    startOnlineMonitor,
    stopOnlineMonitor,
  }
}
