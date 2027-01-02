import { Channel, invoke } from '@tauri-apps/api/core'

export interface Resource {
  id: number
  kind: 'app' | 'web' | 'file'
  name: string
  target: string
  category: string | null
  icon: string | null
  args: string | null
  sort_order: number
  last_launched_at: string | null
  created_at: string
  updated_at: string
  /** 所属速达分区 id（「全部」tab 自定义分组，跨大类）；null = 未分区。与小类 category 正交 */
  zone_id: number | null
  /** 用途说明（非敏感：这个网页/程序/文件是什么） */
  description: string | null
  /** 备注（敏感：可存账号密码/解压密码等，后端 DPAPI 加密落盘；展示侧一律密文 + 小眼睛） */
  remark: string | null
  /** 备注自定义标签（如「账号密码」「解压密码」）；null = 默认「备注」 */
  remark_label: string | null
  /** 命令模式（仅 app，issue #57）：target/args 交给系统 Shell 执行，不是程序文件路径 */
  is_command: boolean
  /** 允许多开（仅 app，issue #64）：点击时跳过「已运行则调度前台」，直接再起一个实例 */
  allow_multi: boolean
}

/** 工作台「自定义速达」槽位内容配置（槽位 id 固定 suda1..suda4，同便签 1/2 池子模式） */
export interface SudaCustomModuleConfig {
  id: string
  /** 内容来源：pinned(手动挑选,顺序=resource_ids) / app / web / file(整个大类) / subcategory(指定小类) / zone(指定分区) */
  source: 'pinned' | 'app' | 'web' | 'file' | 'subcategory' | 'zone'
  /** source = subcategory 时的小类名（resources.category 口径） */
  subcategory: string
  /** source = zone 时的分区 id（resources.zone_id 口径；null = 未指定；成员增删实时过滤、自动跟随） */
  zone_id: number | null
  /** source = pinned 时的资源 id 序（勾选顺序即展示顺序；已删除的资源自动跳过） */
  resource_ids: number[]
}

/** 工作台自定义布局方案（最多保存 3 个；layout 为 placements JSON 数组字符串） */
export interface DashboardLayoutPreset {
  name: string
  layout: string
}

/** 启动密码状态（后端只返回布尔状态，密码/恢复码哈希不出 Rust） */
export interface AppLockStatus {
  hasPassword: boolean
  /** 打开 x-hub 时是否需要先输入密码 */
  onStartup: boolean
  /** 从托盘/最小化恢复主窗口时是否需要重新输入密码 */
  onRestore: boolean
  /** 后端是否锁存着尚未解锁的恢复锁屏请求（前端据此补锁） */
  pendingRestoreLock: boolean
}

/** 设置/修改/重置密码后的结果：恢复码只在这一次返回（后端只存哈希） */
export interface AppLockSetupResult {
  recoveryCode: string
}

/** 本机已安装浏览器（list_installed_browsers，注册表 StartMenuInternet 枚举） */
export interface InstalledBrowser {
  /** 显示名（如 Google Chrome / Microsoft Edge） */
  name: string
  /** 浏览器 exe 绝对路径 */
  exe: string
}

/** 速达小类（ADR 0012）：大类（kind）下单归属的小类，各大类一套、允许同名不同义 */
export interface ResourceSubcategory {
  id: number
  kind: 'app' | 'web' | 'file'
  name: string
  sort_order: number
  is_default: boolean
}

/** 速达分区：「全部」tab 的自定义成组陈列（跨大类、无层级）；一个都没有时「全部」保持平铺。
 *  cols/rows = 分区框固定可见尺寸（卡片格数，新建默认取 config.suda_zone_*，初始 3×2；
 *  issue #62 起是固定窗口：超出 cols×rows 的成员在分区内滚轮滚动，不再把卡片撑高）；
 *  scale = 分区级图标缩放覆盖（issue #37），null = 跟随全局 config.suda_icon_scale */
export interface ResourceZone {
  id: number
  name: string
  sort_order: number
  cols: number
  rows: number
  scale: number | null
}

/** 速达独立应用内浏览器窗口槽位快照（chrome 页挂载时拉取） */
export interface SudaSlotState {
  slot: number
  tabs: string[]
  active: number
}

/** 速达独立浏览器窗口池概览（主窗侧展示） */
export interface SudaSlotSummary {
  slot: number
  tabs: string[]
  active: number
  visible: boolean
}

/** suda_browser_open 的结果：slot=窗口槽位，index=tab 序号，reused=同地址复用 */
export interface SudaOpenResult {
  slot: number
  index: number
  reused: boolean
}

export interface Note {
  id: number
  title: string
  content: string
  created_at: string
  updated_at: string
  /** 所在文件夹（null = 树根） */
  folder_id: number | null
  /** 剪藏来源 URL（普通笔记为空串） */
  source_url: string
  /** 回收站标记（null = 正常；有值 = 已移入回收站） */
  deleted_at: string | null
  /** 自定义树图标（emoji，null = 默认文件图标） */
  icon: string | null
  /** 组内手动排序位（拖拽排序；null = 未手动排序） */
  sort_order: number | null
  /** 笔记形态：text = 文本笔记；sheet = 表格笔记（content 存 xhub-sheet 协议 URL） */
  kind: string
}

export interface Todo {
  id: number
  title: string
  done: boolean
  /** 旧三态优先级（0 普通 / 1 重要 / 2 紧急）。已退役：UI 只读写 quadrant，字段仅载荷兼容保留 */
  priority: number
  /** 四象限归置：1=重要紧急 / 2=重要不紧急 / 3=不重要紧急 / 4=不重要不紧急 */
  quadrant: number
  created_at: string
  updated_at: string
  completed_at: string | null
  /** 截止时刻（毫秒时间戳），无截止为 null */
  due_at: number | null
  /** 提醒时刻（毫秒时间戳），可独立于截止时间设置 */
  remind_at: number | null
  /** 提醒是否已触发（后台到点发过通知即置真） */
  remind_fired: boolean
  /** 提醒通知方式：both=弹窗+声音 / popup=仅弹窗 / sound=仅声音 / none=静默；''=老数据按 popup 处理 */
  remind_notify_mode: string
  /** 父待办 id（子待办），顶级为 null */
  parent_id: number | null
  /** 手动拖拽排序位（分组内升序）；null = 未手动排序，按创建时间倒序 */
  sort_order: number | null
  /** 轻量 Markdown 正文（勾选一律用子待办） */
  description: string
  /** 置顶：脱离日期分组，固定排在列表最顶部「置顶」区 */
  pinned: boolean
  /** 周期规则总开关：once / daily / weekly / monthly / yearly / weekdays / custom */
  repeat_mode: RepeatMode
  repeat_every: number | null
  /** custom：day / week / month / year */
  repeat_unit: RepeatUnit | null
  /** 位掩码 bit0=周一 … bit6=周日 */
  repeat_weekdays: number | null
  /** monthly：1..31，-1 = 月末 */
  repeat_month_day: number | null
  /** monthly：第几个（1..5，-1 = 最后一个） */
  repeat_month_nth: number | null
  /** never / until / count */
  repeat_end_mode: RepeatEndMode | null
  /** until：截止日期（毫秒时间戳） */
  repeat_end_at: number | null
  /** count：共 N 次 */
  repeat_count: number | null
  /** 累计完成次数（统计用，不逐次留历史） */
  repeat_done_count: number
  repeat_last_done_at: string | null
}

export type RepeatMode = 'once' | 'daily' | 'weekly' | 'monthly' | 'yearly' | 'weekdays' | 'custom'
export type RepeatUnit = 'day' | 'week' | 'month' | 'year'
export type RepeatEndMode = 'never' | 'until' | 'count'

/** 周期规则（写入用；与后端 RepeatRule 对齐） */
export interface RepeatRuleInput {
  mode: RepeatMode
  every: number | null
  unit: RepeatUnit | null
  weekdays: number | null
  month_day: number | null
  month_nth: number | null
  end_mode: RepeatEndMode | null
  end_at: number | null
  count: number | null
}

/** 待办标签（与笔记标签是两套独立定义） */
export interface TodoTag {
  id: number
  name: string
  /** '' = 用默认色；否则 #rrggbb */
  color: string
  sort_order: number
  created_at: string
}

/** 待办-标签关联对 */
export interface TodoTagLink {
  todo_id: number
  tag_id: number
}

/** 周期待办的虚拟实例（不落库，仅日历渲染） */
export interface TodoOccurrence {
  todo_id: number
  at_ms: number
}

/** 待办附件：image = 已收编复制的图片（正文在数据根 todos/attachments/<todoId>/）；
 *  file = 原始路径引用（不复制副本）。exists 为现查的源文件存在性（false = 失效态） */
export interface TodoAttachment {
  id: number
  todo_id: number
  kind: 'image' | 'file'
  stored_name: string
  src_path: string
  file_name: string
  mime: string
  size: number
  created_at: string
  exists: boolean
  /** 供 convertFileSrc 渲染的绝对路径：image = 桶内文件；file = 原路径 */
  abs_path: string
}

/** 新建待办的暂存图片（stage_todo_image 返回）：读入内存但不落盘，保存待办后经 addTodoImageData 收编 */
export interface TodoImageStaged {
  data_b64: string
  /** 归一化小写扩展名（jpg），同时用于 data URL mime 推导 */
  ext: string
  file_name: string
  mime: string
}

/** 删除撤销恢复用的附件快照输入（不含 id / exists） */
export interface TodoAttachmentInput {
  kind: 'image' | 'file'
  stored_name: string
  src_path: string
  file_name: string
  mime: string
  size: number
}

export interface Sticky {
  id: number
  slot: number
  content: string
  created_at: string
  updated_at: string
}

export interface DetachedSticky {
  id: number
  slot: number
  content: string
  x: number | null
  y: number | null
  always_on_top: boolean
  created_at: string
  updated_at: string
}

export interface Snippet {
  id: number
  title: string
  content: string
  /** 类型标签（自由词，与笔记/待办两套标签体系无关；空数组 = 无标签） */
  tags: string[]
  is_pinned: boolean
  copy_count: number
  last_copied_at: string
  created_at: string
  updated_at: string
}

/** 开机自启动真实状态：区分「用户意图」与「系统里是否真的会生效」 */
export interface AutostartStatus {
  /** 是否真正会开机自启 = configured && registered && !os_disabled */
  enabled: boolean
  /** 用户开关意图（config.run_at_startup） */
  configured: boolean
  /** Run 键存在且指向当前 exe */
  registered: boolean
  /** 被任务管理器/安全软件在启动项里禁用 */
  os_disabled: boolean
}

export interface ClipboardItem {
  id: number
  content: string
  /** 富文本 HTML 片段（粘贴时优先还原格式） */
  html: string | null
  /** 来源应用 */
  source_app: string | null
  is_pinned: boolean
  /** 条目类型：text / image / file */
  kind: 'text' | 'image' | 'file'
  /** 图片快照文件路径（kind=image 时非空） */
  image_path: string | null
  /** 文件路径列表（kind=file 时非空） */
  file_paths: string[]
  created_at: string
  updated_at: string
}

/** 剪贴板历史**列表项**（`clipboardList` 返回）：content 只是前 200 字符的预览、不带 html。
 *  列表单行省略只看得到前几十字符，每页 50 条不再把全量正文经 IPC 搬运。
 *  ⚠️ 需要全文的动作（存为速记 / 加入提示词库）先走 `clipboardGet(id)` 取整条；
 *  粘贴/复制按 id 交给后端（`clipboardPaste` / `clipboardCopy`），不受影响。 */
export interface ClipboardListItem {
  id: number
  /** 前 200 字符的预览，**不是全文** */
  content: string
  /** 来源应用 */
  source_app: string | null
  is_pinned: boolean
  /** 条目类型：text / image / file */
  kind: 'text' | 'image' | 'file'
  /** 图片快照原图路径（kind=image 时非空）；列表展示用 `clipboardThumb` 的缩略图 */
  image_path: string | null
  /** 文件路径列表（kind=file 时非空） */
  file_paths: string[]
  created_at: string
  updated_at: string
}

/** 剪贴板列表类型筛选（不传/空串 = 全部） */
export type ClipboardListKind = 'text' | 'image' | 'file'

/** `clipboardList` 的一页：items 当前页，total 为同搜索词+类型条件的命中总数 */
export interface ClipboardListPage {
  items: ClipboardListItem[]
  total: number
}

export interface ClipboardInfo {
  paused: boolean
  max_items: number
  ttl_days: number
  total: number
  shortcut: string
}

export interface WindowState {
  width: number
  height: number
  x: number | null
  y: number | null
  always_on_top: boolean
}

/**
 * 应用配置（与 Rust `AppConfig` 对应的前端类型；**少数字段故意缺席**）。
 *
 * ⚠️ 判据：**这个类型里有没有某个字段，都不代表前端说了算**。凡是在后端
 * `config.rs::BACKEND_MANAGED_FIELDS` 里登记的字段，一律以磁盘为准（合并实现见
 * `config.rs::merge_disk_authoritative`，三条回归测试守着）。两种情形**都会**覆盖磁盘：
 *   - 前端认识它（如 `chat_models`、`chat_window_*`、`floating_ball_*`、`skipped_update_version`）
 *     → 提交时带的是**启动快照**里的旧值；
 *   - 前端不认识它（如 `dev_extensions`、`dev_mode_enabled`、`skill_roots`）→ 序列化后整份提交，
 *     反序列化时按 `AppConfig::default()` 的**同名字段值**补缺（容器级 `#[serde(default)]`），
 *     照样把磁盘值冲掉（`skill_roots` 那次事故就是这么发生的）。
 * 所以「不放进这个类型」**不是**保护手段——唯一的保护是「合并 + 登记 + 测试」这三件套。
 *
 * 新增「只由后端命令写盘」的字段时：连同 `merge_disk_authoritative`、`BACKEND_MANAGED_FIELDS`
 * 一起改（清单见 `AGENTS.md` 的配置约定）；确实需要前端读写某个字段，也请连同合并逻辑一起改。
 */
export interface AppConfig {
  theme_mode: string // 'light' | 'dark' | 'system'
  theme_preset: string // 'indigo' | 'green' | 'morandi' | 'midnight'
  accent_color: string | null // hex like '#5b5bf5'; null = follow preset recommended
  /** 应用壁纸绝对路径（空 = 未设置，回退主题渐变背景） */
  wallpaper_path: string
  /** 壁纸整屏静态模糊（默认开启，见 ADR 0002） */
  wallpaper_blur: boolean
  /** 壁纸蒙版：主题底色罩层不透明度（0–0.85，默认 0.3） */
  wallpaper_veil: number
  /** 沉浸模式：卡片真毛玻璃局部取景模糊（ADR 0003 受控例外，默认关） */
  wallpaper_immersive: boolean
  /** 卡片玻璃透明度（0.4–1.0，默认 1.0 = 不透明） */
  glass_opacity: number
  /** 工作台外框圆角（默认开启）：主窗四角 12px 圆角；关闭即直角 */
  workbench_rounded: boolean
  sidebar_toggle: boolean // 侧边栏展开/收缩功能开关（默认关闭）
  /** 侧边栏展开态宽度（px，200–360，默认 220）；收起态恒为 56px */
  sidebar_width: number
  window: WindowState
  global_shortcut: string
  dashboard_mid_content: string
  /** 工作台自定义布局（placements JSON 数组字符串；空串 = 未自定义，回退推荐布局） */
  dashboard_layout: string
  /** 用户保存的默认布局快照（placements JSON 数组字符串；空串 = 未保存过，恢复默认不可用） */
  dashboard_default_layout: string
  /** 用户保存的自定义布局方案（最多 3 个；不含当前生效布局） */
  dashboard_layout_presets: DashboardLayoutPreset[]
  countdown_sound: boolean
  clock_quote: string // 时钟卡片语录（可配置，空串回退默认）
  notice_duration_ms: number // 右下角通知弹窗驻留时长（毫秒，1000–60000）
  online_enabled: boolean // 联网功能总开关（默认开）
  /** 云同步「自动同步」开关（默认关）：开 = outbox 非空 / 定时 / 聚焦自动同步；关 = 只手动「立即同步」 */
  sync_auto_enabled: boolean
  /** AI 助手默认权限档：readonly（仅可查看）/ ask（每次都问，默认）/ full（完全权限）。
   *  对话框快捷切换未手动调整时以此初始化；后端命令缺省回落同款安全默认 ask */
  agent_permission_mode: string
  /** 「关于我」自画像（Agent system prompt 第四段；空串 = 不注入该段） */
  agent_about_me: string
  /** 完全权限档下危险操作仍弹确认（子开关，默认关：完全权限 = 风险自担） */
  agent_prompt_on_dangerous: boolean
  /** AI 助手调用扩展工具的总开关（默认开）：关闭后扩展声明的 AI 工具整体退出聚合清单 */
  agent_ext_tools_enabled: boolean
  /** 每扩展授权（缺项 = 允许）：扩展设置弹窗「允许 AI 助手调用」写入 */
  agent_ext_tool_grants?: Record<string, boolean>
  /** 长会话自动压缩（2026-12-30）：发消息前估算上下文字符数，超过阈值就把「最近 N 轮之外」的完整 turn
 *  交给当前模型摘要化（Claude Code / Codex 同款）；上下文窗口小的模型请调低，0 = 关闭 */
  agent_compact_threshold_chars: number
  /** 压缩时原样保留的最近完整 turn 数（下限 1）：本轮 user 消息所在的 turn 永远不进摘要 */
  agent_compact_keep_turns: number
  /** 单回合限制总开关（默认关闭，对齐 DSH：agent loop 无内置回合预算）；关闭时超时 / token / 轮数都不生效 */
  agent_turn_budget_enabled?: boolean
  /** 回合超时秒数（仅开关开启时生效，0 = 不限） */
  agent_turn_timeout_secs?: number
  /** 回合 token 预算（仅开关开启时生效，只计未缓存输入 + 输出，0 = 不限） */
  agent_turn_token_budget?: number
  webview_mem_low_on_hide: boolean // 隐藏窗口降低内存占用（默认开）：隐藏时 WebView2 内存级别设 Low，显示前恢复 Normal
  weather_city: string // 天气城市展示名（空串 = 未配置）
  weather_lat: number // 天气纬度缓存
  weather_lng: number // 天气经度缓存
  quote_source: string // 名言来源：online / local
  chat_models: ChatModelConfig[]
  /** 知识库检索增强配置（只经 embedding_* / rerank_* / kb_enhancement_settings_save 命令写盘；Key 不在配置里） */
  embedding_provider_name?: string
  embedding_base_url?: string
  embedding_model?: string
  embedding_dim?: number | null
  rerank_provider_name?: string
  rerank_base_url?: string
  rerank_model?: string
  knowledge_context_enabled?: boolean
  knowledge_context_model?: string
  knowledge_parent_child_enabled?: boolean
  chat_panel_width: number
  chat_panel_open: boolean
  /** AI 对话面板透明度（0.5–1.0，设置中可调） */
  chat_panel_opacity: number
  /** AI 对话面板方位：left / right / top / bottom */
  chat_panel_side: string
  /** AI 对话面板在顶部/底部方位时的高度（px） */
  chat_panel_height: number
  /** AI 对话是否以独立窗口打开（false = 主窗内嵌抽屉） */
  chat_window_mode: boolean
  /** 全局记住的 AI 对话模型选择（无会话态/新建会话使用；空串 = 未设置） */
  chat_selected_model: string
  /** AI 对话独立窗口尺寸（逻辑 px，由后端拖拽/缩放记忆） */
  chat_window_width: number
  chat_window_height: number
  /** AI 对话独立窗口位置（物理 px，由后端记忆） */
  chat_window_x: number | null
  chat_window_y: number | null
  /** AI 对话独立窗口是否置顶 */
  chat_window_pinned: boolean
  /** 剪贴板历史全局呼出快捷键 */
  clipboard_shortcut: string
  /** 全局搜索呼出快捷键（默认 Ctrl+K） */
  search_shortcut: string
  /** AI 对话呼出快捷键（默认 Ctrl+Shift+K） */
  chat_shortcut: string
  /** 速记呼出快捷键（默认 Ctrl+Shift+N）：唤起主窗→切速记视图→聚焦新建 */
  notes_shortcut: string
  /** 截图呼出快捷键（默认 Ctrl+Shift+A）：唤起选区层，框选松手直接出图 */
  shot_shortcut: string
  /** 历史兼容字段：GIF 录制入口已并入截图调整态工具条，不再单独注册热键 */
  recorder_shortcut: string
  /** GIF 保存目录（空 = 默认 数据根/captures；失效时后端自动回退默认） */
  recorder_save_dir: string
  /** GIF 录制默认帧率（1-60，默认 20；选区层不再逐次选择） */
  recorder_fps: number
  /** 各全局快捷键是否启用（默认开）：关掉 = 注销热键但保留键值，重开即恢复 */
  global_shortcut_enabled: boolean
  clipboard_shortcut_enabled: boolean
  search_shortcut_enabled: boolean
  chat_shortcut_enabled: boolean
  notes_shortcut_enabled: boolean
  shot_shortcut_enabled: boolean
  /** 历史兼容字段（GIF 录制已并入截图工具栏，不再有独立开关） */
  recorder_shortcut_enabled: boolean
  /** 剪贴板历史最大条数（含置顶） */
  clipboard_max_items: number
  /** 非置顶记录保留天数 */
  clipboard_ttl_days: number
  /** 暂停剪贴板记录 */
  clipboard_paused: boolean
  /** 粘贴快捷键方式：auto / ctrl_v / ctrl_shift_v / shift_insert */
  clipboard_paste_method: string
  /** 速达网页默认打开方式：panel(内嵌面板) / window(独立应用内浏览器窗口) / system(系统默认浏览器) */
  suda_web_open_mode: string
  /** 工作台「自定义速达」槽位内容配置（suda1..suda4） */
  suda_custom_modules: SudaCustomModuleConfig[]
  /** 工作台「系统资源」卡片显示的指标 id 列表（顺序即展示顺序；空 = 未自定义回退默认） */
  sys_monitor_metrics: string[]
  /** 速达内嵌面板是否显示工具栏（默认不显示，隐藏时整个面板区域只渲染网页） */
  suda_panel_toolbar: boolean
  /** 速达卡片/图标全局缩放档位（issue #37）：0.6 特小 / 0.8 小 / 1.0 标准 / 1.2 大 / 1.4 特大；分区级可覆盖 */
  suda_icon_scale: number
  /** 速达分区统一尺寸（卡片格数，issue #62）：顶部「分区尺寸」选择器写入并批量应用，新建分区沿用 */
  suda_zone_cols: number
  suda_zone_rows: number
  /** 工作台「最近使用」卡片手动排序的资源 id 序（空 = 未拖过，按启动时间自动排）；
   *  口径见 utils/recentOrder.ts，真卡与缩印预览共用 */
  recent_manual_order: number[]
  /** 最近一次手动排序的时刻（毫秒时间戳）：晚于它启动的条目算「新启动」插到手动序之前 */
  recent_manual_at: number
  /** 记录剪贴板图片（默认开启） */
  clipboard_image_enabled: boolean
  /** 记录剪贴板文件（默认开启） */
  clipboard_file_enabled: boolean
  /** 全局字体缩放系数（0.85–1.30，默认 1.0） */
  font_scale: number
  /** 便签模块字体缩放系数（相对全局的额外缩放，默认 1.0） */
  font_sticky: number
  /** 速记模块字体缩放系数 */
  font_notes: number
  /** 提示词模块字体缩放系数 */
  font_prompt: number
  /** 待办模块字体缩放系数 */
  font_todo: number
  /** 速记编辑器模式：wysiwyg（实时预览）/ split（分屏预览）/ source（源码） */
  note_editor_mode: string
  /** 速记 AI 深度整理模型：''=自动 / 'x-hub 平台'=平台负载切换 / 'platform:<名>'=指定平台模型 / 其余=自备模型名 */
  note_ai_model: string
  /** 速记回收站保留天数（0 = 永久保留，默认）。启动时与设置变更时按此清理 */
  note_trash_retention_days: number
  /** service 扩展运行时策略：auto / builtin / system */
  runtime_strategy: string
  /** 全局自动信任 service 扩展（默认关）：开启后新装/更新的 service 扩展无需逐个「去授权」 */
  service_auto_trust: boolean
  /** 固定到左侧栏的扩展 id 列表（点击侧栏菜单即在主区打开对应扩展） */
  sidebar_extensions: string[]
  /** 扩展「默认打开方式」映射：extId → view / window / drawer（未设置时侧栏点击默认 view） */
  extension_open_modes: Record<string, string>
  /** 扩展「链接打开方式」映射：extId → inapp（应用内浏览器，默认）/ browser（系统浏览器） */
  extension_link_modes: Record<string, string>
  /** 扩展常驻后台（extId 列表）：该扩展的 view 实例切页不销毁（本会话首次打开起常驻，重启后不自动恢复） */
  extension_keep_alive: string[]
  /** 扩展随应用启动（extId 列表）：常驻的加强项，应用启动后自动挂载常驻实例 */
  extension_autostart: string[]
  /** 标题栏小部件边框（默认开）：小部件带玻璃底座 + 描边；关掉后内容直接浮在标题栏上 */
  titlebar_widget_border: boolean
  /** 标题栏小部件位置映射（extId → left/center/right）：左/中/右各显一个，缺省居中 */
  titlebar_widget_positions: Record<string, string>
  /** 扩展中心列表点击行为：detail（默认，点行看详情）/ open（点行直接打开） */
  extension_row_click: 'detail' | 'open'
  /** 开机自启动（登录 Windows 时自动驻留托盘） */
  run_at_startup: boolean
  /** 自动升级总开关（默认开启） */
  auto_update_enabled: boolean
  /** 静默检查更新频率（小时，默认 4） */
  update_interval_hours: number
  /** 用户「跳过此版本」记录的版本号（空 = 未跳过） */
  skipped_update_version: string
  /** 「稍后再提示」暂停到点（epoch 毫秒，0 = 未暂停） */
  update_snooze_until_ms: number
  /** 桌面悬浮球总开关（ADR 0004，默认开启）：主窗口隐藏时在桌面显示悬浮球 */
  floating_ball_enabled: boolean
  /** 悬浮球贴边自动隐藏（拖到屏幕边缘附近松手 → 半隐只露一半，悬停完整露出） */
  floating_ball_auto_hide: boolean
  /** 与主窗口同时显示：主窗可见时球保持常驻（默认 false = 仅主窗隐藏/最小化时出现） */
  floating_ball_with_main: boolean
  /** 环形快捷菜单按钮 id 列表（view:xxx / act:xxx，去重后最多 8 个） */
  floating_ball_buttons: string[]
  /** 悬浮球窗口位置（物理 px，拖拽后由后端记忆） */
  floating_ball_x: number | null
  floating_ball_y: number | null
  /** 悬浮球静止态保持转动（炫酷模式，默认关）：开启 = 陀螺环常转 + canvas 满帧（旧版行为，更耗电） */
  floating_ball_idle_spin: boolean
}

export interface AppInfo {
  version: string
}

/** AI 对话独立窗口状态（Rust chat_window::chat_window_get_state） */
export interface ChatWindowState {
  /** 是否采用「独立窗口」形态（与主窗内嵌抽屉互斥） */
  mode: boolean
  /** 是否置顶 */
  pinned: boolean
  /** 当前是否可见 */
  visible: boolean
}

/** 悬浮球停靠边（球心落在该侧屏幕/工作区边缘，球体一半藏屏外） */
export interface BallDock {
  left: boolean
  right: boolean
  top: boolean
  bottom: boolean
}

/** 悬浮球状态（Rust floating_ball::get_state） */
export interface FloatingBallState {
  enabled: boolean
  /** 贴边自动隐藏开关（取代旧「贴边吸附」） */
  auto_hide: boolean
  /** 与主窗口同时显示（主窗可见时球保持常驻） */
  with_main: boolean
  buttons: string[]
  /** 记忆的球心位置（物理 px，拖拽后由后端记忆） */
  x: number | null
  y: number | null
  /** 静止态保持转动（炫酷模式）：前端据此跳过 rings-idle 暂停与 24fps 降帧 */
  idle_spin: boolean
  /** 当前停靠边：前端据此做「悬停滑出露全」的 CSS 平移 */
  dock: BallDock
  /** 球态窗口逻辑边长（前端 resize 失配自检的期望值之一） */
  ball_size: number
  menu_size: number
}

/** 主题配置（悬浮球等独立窗口自取：主窗 useTheme 推送之外的初始值来源） */
export interface ThemeConfig {
  mode: string
  preset: string
  accent: string | null
}

/** 已安装扩展的注册表项（后端 extension.rs 扫描返回） */
export interface ExtensionEntry {
  id: string
  name: string
  version: string
  /** web | service */
  runtime: 'web' | 'service'
  /** module | view | window | drawer */
  kind: string
  surfaces: string[]
  open_in: string[]
  permissions: string[]
  description: string
  /** 作者署名（manifest.author；发布弹窗预填，市场卡片与详情页展示） */
  author: string | null
  /** 分类（manifest.category；扩展中心分类筛选用，null = 归入「其他」） */
  category: string | null
  /** 图标文件绝对路径（存在时才非空） */
  icon: string | null
  /** 扩展目录绝对路径 */
  dir: string
  /** 来源：installed（已装，位于扩展根）| dev（「我的扩展」直挂的本机源码目录） */
  source: 'installed' | 'dev'
  /** manifest 缺失 / 解析失败时为 true */
  invalid: boolean
  error: string | null
  /** 条件禁用求值结果（manifest.disabled 命中） */
  disabled: boolean
  /** 缺失的宿主能力（manifest.requires 中宿主未实现的） */
  missing_capabilities: string[]
  /** 缺失的依赖扩展 id（manifest.dependsOn 中未安装的） */
  missing_dependencies: string[]
  /** 扩展声明的依赖扩展 id（manifest.dependsOn） */
  depends_on: string[]
  /** 暴露给其它扩展调用的方法名（manifest.expose） */
  expose: string[]
  /** 快捷动作（manifest.actions，能力注入） */
  actions: { id: string; title: string; surface: string; shortcut?: string | null }[]
  /** 带 shortcut 槽位的动作（声明层：state 未裁定、effective_key = 默认键；裁定结果见 listExtensionShortcuts） */
  shortcuts: ExtensionShortcutInfo[]
  /** 工作台模块形态声明（manifest.moduleVariants；module 形态多形态注册，空 = 单个默认形态） */
  module_variants: ExtensionModuleVariant[]
  /** 工作台模块选项（manifest.moduleOptions；module 卡片表头默认显隐） */
  module_options: ExtensionModuleOptions
  /** 标题栏小部件默认显示位（manifest.titlebarOptions.position；null = 未声明/取值非法，按居中，用户显式设置优先） */
  titlebar_position: string | null
  /** 安装时间（目录创建时间，RFC3339；「已安装」列表按此排序，最后安装的在最下面） */
  installed_at: string | null
  /** 声明给 AI 助手的工具（manifest.agent.tools 校验后的合格子集，空 = 未声明） */
  agent_tools: ExtensionAgentTool[]
}

/** 某个带 shortcut 槽位的扩展动作的快捷键信息（后端 extension.rs::ExtensionShortcutInfo，snake_case） */
export interface ExtensionShortcutInfo {
  action_id: string
  title: string
  surface: string
  /** manifest 原文（"" = 空槽位） */
  shortcut: string
  /** 当前生效的键（没改过 = shortcut；unbound 时为空） */
  effective_key: string
  /** 被用户 / 扩展改过（设置页据此显示「恢复默认」） */
  customized: boolean
  /** active | unbound | conflict | invalid | disabled */
  state: string
  /** conflict / invalid / disabled 的原因（设置页红字直接展示） */
  reason: string | null
}

/** 设置页「扩展快捷键」按扩展分组（后端 ext_shortcut.rs::ShortcutGroup） */
export interface ExtensionShortcutGroup {
  ext_id: string
  ext_name: string
  shortcuts: ExtensionShortcutInfo[]
}

/** ext-shortcut 事件 payload（Rust FiredPayload，camelCase） */
export interface ExtShortcutFired {
  extId: string
  extName: string
  actionId: string
  surface: string
  title: string
  /** 该扩展独立窗是否存在：background 动作据此分工——独立窗在归独立窗投递，否则归主窗 */
  windowOpen: boolean
}

/** 扩展声明给 AI 助手的工具（后端 extension.rs::AgentToolDecl） */
export interface ExtensionAgentTool {
  name: string
  description: string
  /** AI 侧审批档：read / write / dangerous（与扩展 permissions 两套体系） */
  level: 'read' | 'write' | 'dangerous'
  /** 参数 JSON Schema（object；null = 无参） */
  parameters: Record<string, unknown> | null
  /** 返回值形状说明（空串 = 未声明） */
  returns: string
}

/** 工作台模块选项（后端 extension.rs::ModuleOptions） */
export interface ExtensionModuleOptions {
  /**
   * 作者对 module 卡片宿主表头的声明：
   * `null`/缺省 = 未声明（默认不显示表头）；`false` = 默认显示；`true` = 默认不显示。
   * 用户仍可在布局编辑器里按卡片覆盖。
   */
  default_hide_title: boolean | null
}

/** 「我的扩展」状态（后端 extension.rs::DevModeStatus） */
export interface DevModeStatus {
  /** ⚠️ 兼容字段，恒为 true：v0.6.x 起没有开发者模式开关，登记即加载 */
  enabled: boolean
  extensions: DevExtensionInfo[]
}

/** 单个本机源码目录的解析结果 */
export interface DevExtensionInfo {
  /** 注册的源码目录绝对路径 */
  path: string
  id: string
  name: string
  version: string
  /** manifest 是否可解析 */
  valid: boolean
  /** valid=false 时的原因 */
  error: string | null
  /** 与已装扩展同 id（此时不会被加载，已装优先） */
  conflict: boolean
  /** 目录当前是否存在 */
  exists: boolean
}

/** 内置技能包元信息（后端 skills.rs::SkillInfo） */
export interface SkillInfo {
  id: string
  name: string
  description: string
  /** 安装到目标 skills 根下的子目录名 */
  dir_name: string
  /** 文件数 */
  file_count: number
  /** 原始字节数 */
  size: number
  /** 内容哈希（sha256 前 16 位；展示与「可更新」判定） */
  hash: string
  /** 随客户端版本 */
  app_version: string
}

/** 一个 skills 安装目标（= 某助手的 skills 根目录） */
export interface SkillTarget {
  /** 展示名（Claude Code / DSH / Codex / 自定义目录） */
  label: string
  /** skills 根目录绝对路径 */
  path: string
  /** auto = 自动探测的已知助手目录；custom = 用户添加的自定义目录 */
  kind: 'auto' | 'custom'
  /** 目标下已存在本技能目录 */
  installed: boolean
  /** 已安装且内容与内置一致（无需更新） */
  up_to_date: boolean
  /** 目录存在但不是本客户端装的（无标记文件）：覆盖前需二次确认 */
  foreign: boolean
  /** 标记里记录的安装版本（无标记时为 null） */
  installed_version: string | null
}

/** 技能总览（get_skill_overview 返回） */
export interface SkillOverview {
  skill: SkillInfo
  targets: SkillTarget[]
}

/** 发布前本地预检结果（level: ok/warn/error；clean = 无 error） */
export interface PrecheckResult {
  clean: boolean
  items: { level: 'ok' | 'warn' | 'error'; label: string; detail?: string }[]
}

/** 一台在线设备（多设备登录；每台一条 token，可单独撤销） */
export interface AccountDevice {
  id: number
  label: string
  created_at: number
  last_seen_at: number
  /** 是不是本机（当前正在用的这枚 token）：本机不能「撤销」，否则等于把自己踢下线 */
  current?: boolean
}

/** 发布配额（服务端只回剩余次数与每日重置时刻，不回上限） */
export interface PublishQuota {
  drafts_remaining?: number
  published_remaining?: number
  daily_submits_remaining?: number
  /** 每日提交额度的重置时刻（epoch ms，服务端本地自然日 0 点）；旧服务端没有该字段 */
  daily_reset_at?: number
}

/** 发布提交结果（关卡逐项结论；客户端只展示服务端结论，不内置任何审核规则） */
export interface SubmitResult {
  id: number
  /** pending_review / gate_failed */
  status: string
  gatePassed: boolean
  gateItems: { id: string; label: string; ok: boolean; detail?: string | null }[]
  extId: string
  version: string
  /** 剩余配额（服务端只回剩余次数，不回上限） */
  quota: PublishQuota | null
}

/** 我的一条提交记录 */
export interface DevSubmissionRow {
  id: number
  ext_id: string
  version: string
  runtime: string
  status: string
  review_note: string
  size: number
  created_at: number
  reviewed_at: number | null
  has_ai_report: number
}

/** 提交详情（含关卡逐项结论；**不含** AI 预审报告——那是给审核者看的） */
export interface DevSubmissionDetail extends DevSubmissionRow {
  market: { changelog?: string; minAppVersion?: string; homepage?: string }
  permissions: string[]
  gate_report: { id: string; label: string; ok: boolean; detail?: string | null }[]
}

export interface DevSubmissionList {
  submissions: DevSubmissionRow[]
  total: number
  quota: PublishQuota
}

/** 平台账号状态（后端 account.rs::AccountStatus） */
export interface AccountStatus {
  /** 是否已登录（本地存在 token） */
  loggedIn: boolean
  /** 服务端地址（空 = 未配置） */
  serverUrl: string
  username: string
  role: string
  quotaTotal: number
  quotaRemaining: number
  /** 积分账本（权威口径）：平台模型按 token 折算扣积分，1 次 ≈ 10 积分。
   *  ⚠️ 字段名与后端 serde 序列化严格一致（account.rs 是 credit 单数）——
   *  写成 credits 复数会静默读到 undefined（徽标曾显示「剩余 undefined 积分」） */
  creditTotal: number
  creditRemaining: number
  /** 已兑换邀请码（= 有权益：额度 + 可申请开发者） */
  inviteRedeemed: boolean
  /** none / pending / approved / rejected */
  developerStatus: 'none' | 'pending' | 'approved' | 'rejected'
  canApplyDeveloper: boolean
  /** 已登录但拉取失败时的原因（网络不可用等） */
  error: string | null
}

/** GitHub 设备码登录：发起结果 */
export interface GithubDeviceStart {
  pollId: string
  userCode: string
  verificationUri: string
  interval: number
  expiresIn: number
}

/** GitHub 设备码登录：轮询结果 */
export interface GithubPollResult {
  /**
   * pending = 还没授权；slow_down = GitHub 要求降低轮询频率（必须把间隔 +5s 再继续，
   * 否则它会一直回 slow_down —— 表现为「浏览器已授权、客户端永远等待」）；ok = 登录成功
   */
  status: 'pending' | 'slow_down' | 'ok' | 'error'
  message: string | null
}

/** 邮箱验证码发送结果（服务端未配置发信时 ok=false + 说明） */
export interface EmailSendResult {
  ok: boolean
  message: string | null
}

/** 开发者申请状态 */
export interface DevApplyStatus {
  /** none / pending / approved / rejected */
  status: string
  reviewNote: string
  isDeveloper: boolean
  inviteRedeemed: boolean
}

/** manifest.moduleVariants 里的单个形态声明（与 Rust ModuleVariant 对齐） */
export interface ExtensionModuleVariant {  id: string
  name: string
  minW: number
  minH: number
  idealW: number
  idealH: number
}

/** 市场清单里的一条扩展（v2：R2 远端清单格式） */
export interface MarketExtension {
  id: string
  name: string
  version: string
  description: string
  runtime: string
  author: string
  /** 下载地址（zip 包，R2 公开 URL） */
  downloadUrl: string
  /** zip 包 sha256（hex 小写），下载后校验 */
  sha256: string
  /** zip 包字节大小（0 = 未知） */
  size: number
  /** 市场卡片图标 URL（https，直接 <img> 加载） */
  icon: string
  /** 宿主最低版本门槛（如 "0.3.0"） */
  minAppVersion: string
  /** 本版本更新说明 */
  changelog: string
  /** 项目主页 */
  homepage: string
  /** 官方内置扩展标记 */
  required: boolean
  /** 截图（展示物料，完整 URL；老清单没有此字段 = 空数组 → 详情页显示「作者未提供截图」） */
  screenshots: string[]
  /** 该扩展申请的权限（发布时由服务端从 manifest 写入；老清单缺此字段 = 未提供） */
  permissions?: string[]
  /** 分类（发布时作者自选、随 manifest 透传；老清单缺此字段 = 归入「其他」） */
  category?: string
  /** 官方扩展标记（平台官方自营账号发布时由服务端打上；老清单缺此字段，com.x-hub.* 前缀等价官方） */
  official?: boolean
  /** 安装次数（服务端下发清单时实时注入，按「机器 × 扩展」去重；老清单/本地缓存缺此字段 = 未知） */
  installCount?: number
  /** 本版本上架时间（ISO8601；市场「按发布时间」排序用，老条目缺此字段 = 排最旧） */
  publishedAt?: string
}

/** 市场状态（get_market_registry / refresh_market_registry 返回） */
export interface MarketStatus {
  extensions: MarketExtension[]
  /** 清单更新时间（远端 updatedAt 透传） */
  last_updated: string
  /** remote（刷新成功）/ cache（离线或验签失败回退） */
  source: 'remote' | 'cache'
  /** 拉取/验签失败原因（source=cache 时非空） */
  error: string | null
  /** 撤销列表（`id@version`）：已装扩展命中则警示并停止自动更新（不静默卸载/禁用） */
  revoked: string[]
}

/** 扩展反馈类型（提交时三选一） */
export type ExtensionFeedbackKind = 'bug' | 'idea' | 'question'

/**
 * 一条扩展反馈（后端 feedback.rs::ExtensionFeedback）。
 * 公开列表接口不返回 contact / diagnostics / app_version / hidden —— 那几个字段只给开发者收件箱。
 */
export interface ExtensionFeedback {
  id: number
  kind: ExtensionFeedbackKind
  /** 提交时的展示名；null = 匿名 */
  author_name: string | null
  body: string
  /** open（待处理）/ replied（已回复）/ resolved（已解决） */
  status: 'open' | 'replied' | 'resolved'
  /** 开发者公开回复 */
  reply: string | null
  replied_at: number | null
  /** 提交时的扩展版本（老数据可能为空） */
  ext_version: string | null
  created_at: number
  // ---- 仅开发者收件箱返回 ----
  /** 联系方式（仅开发者与平台管理员可见） */
  contact?: string | null
  /** 诊断信息（仅开发者与平台管理员可见） */
  diagnostics?: string | null
  app_version?: string | null
  hidden?: boolean
}

/** 收件箱里一个已发布扩展的未读数（feedback_inbox_unread 返回） */
export interface FeedbackUnreadExtension {
  ext_id: string
  name: string
  version: string
  unread: number
}

export interface FeedbackUnread {
  total: number
  extensions: FeedbackUnreadExtension[]
}

/** 公开反馈列表的一页（total = 全部条数，不受 limit 截断） */
export interface ExtensionFeedbackPage {
  total: number
  items: ExtensionFeedback[]
}

/** 扩展打包结果（pack_extension_archive 返回） */
export interface PackedArchive {
  /** 产物绝对路径（.xhpack，zip 格式） */
  path: string
  id: string
  version: string
  size: number
  /** 产物 sha256（hex 小写） */
  sha256: string
}

/** 市场下载进度事件负载（market-download-progress） */
export interface MarketDownloadProgress {
  id: string
  received: number
  total: number | null
}

/** 应用更新信息（check_for_update / download_update / get_update_status / update-available 负载） */
export interface UpdateInfo {
  /** 是否有可用更新（已命中版本且未下载） */
  available: boolean
  /** 目标版本号（空 = 无目标版本） */
  version: string
  /** 更新说明摘要 */
  notes: string
  /** 本次更新 zip 大小（0 = 未知） */
  size: number
  /** 该更新是否为便携版专属 */
  portable: boolean
  /** 是否已就绪待重启应用（下载完成并写好标记） */
  ready: boolean
  /** 当前应用的版本号 */
  current: string
}

export interface DataPathInfo {
  /** 当前数据根绝对路径 */
  path: string
  /** default（默认 %APPDATA% 路径）/ custom（用户自定义）/ portable（便携模式，跟随程序目录） */
  mode: 'default' | 'custom' | 'portable'
}

// 开机自启动已按用户要求移除（2026-10-31，macOS 移植版）：后端命令仍在
//（留作后续恢复入口），前端不再提供设置项与调用。


export interface WeatherCurrent {
  temperature: number
  apparent_temperature: number
  relative_humidity: number
  wind_speed: number
  weather_code: number
  city: string
}

export interface Quote {
  content: string
  from: string
}

export interface GeoLocation {
  name: string
  lat: number
  lng: number
}

export interface ClientErrorPayload {
  message: string
  detail: string | null
}

export interface Tag {
  id: number
  name: string
  created_at: string
  /** 内置标签（「剪藏」）不可改名/删除 */
  builtin: boolean
}

/** 笔记文件夹（单归属、可嵌套；builtin = 内置「剪藏」，ADR 0015） */
export interface NoteFolder {
  id: number
  name: string
  parent_id: number | null
  sort_order: number
  builtin: boolean
  created_at: string
}

/** 双链出链项（to_note_id = null 表示未链接提及） */
export interface NoteLinkOut {
  to_title: string
  to_note_id: number | null
}

/** 双链入链项 */
export interface NoteLinkIn {
  from_note_id: number
  from_title: string
}

export interface NoteLinks {
  outgoing: NoteLinkOut[]
  incoming: NoteLinkIn[]
}

/** 孤儿图片清理报告（dry_run 先出报告，确认后真删） */
export interface NoteImageGcReport {
  dry_run: boolean
  total_files: number
  referenced: number
  orphan_files: string[]
  removed: number
  failed: number
}

export interface InitialData {
  resources: Resource[]
  notes: Note[]
  note_folders: NoteFolder[]
  todos: Todo[]
  stickies: Sticky[]
  detached: DetachedSticky[]
  countdowns: Countdown[]
  tags: Tag[]
  config: AppConfig
}

export interface SearchResult {
  resources: Resource[]
  notes: Note[]
  todos: Todo[]
  /** 提示词（命中后一键复制） */
  snippets: Snippet[]
  /** 剪贴板历史（命中后写回系统剪贴板） */
  clipboard: ClipboardItem[]
}

export interface NoteTagRow {
  note_id: number
  tag_id: number
}

export interface Countdown {
  id: number
  name: string
  /** once / daily / interval */
  repeat_mode: string
  /** 下一次到点时刻（毫秒时间戳） */
  end_at: number
  /** 周期总长（毫秒），用于水位进度 */
  total_ms: number
  interval_minutes: number | null
  paused: boolean
  paused_remaining_ms: number | null
  finished: boolean
  floated: boolean
  float_x: number | null
  float_y: number | null
  created_at: string
  updated_at: string
}

// ---- 截图 / GIF 录屏（recorder.rs） ----

/** 屏幕区域（物理像素、屏幕坐标） */
export interface RecRegion {
  x: number
  y: number
  width: number
  height: number
}

/** GIF 录制结果 */
export interface RecorderResult {
  path: string
  width: number
  height: number
  frames: number
  duration_ms: number
  size_bytes: number
}

/** 截图标注：一笔/一形 = 归一化坐标（相对选区左上角 0..1）。
 *  stroke 用 points（轨迹点列）；rect / ellipse 用 x/y/w/h（归一化包围盒） */
export interface CaptureAnnotation {
  kind: 'stroke' | 'rect' | 'ellipse'
  points?: [number, number][]
  x?: number
  y?: number
  w?: number
  h?: number
}

/** 截图结果（图已复制剪贴板，不落盘） */
export interface CaptureShotResult {
  width: number
  height: number
  size_bytes: number
}

/** 贴图结果（图同时在剪贴板 + 钉屏展示） */
export interface PinShotResult {
  slot: number
  path: string
  width: number
  height: number
}

export interface DroppedAppInfo {
  name: string
  target: string
  icon: string | null
}

export interface InstalledAppInfo {
  name: string
  target: string
  icon: string | null
}

/** 桌面扫描结果项；kind 为展示分类，`folder` 导入速达时归入 `file` 大类 */
export interface DesktopEntry {
  name: string
  target: string
  icon: string | null
  kind: 'app' | 'web' | 'file' | 'folder'
  /** 桌面快捷方式原始路径（仅 .lnk/.url 有），供「导入后清理桌面快捷方式」 */
  source: string | null
}

/** 浏览器书签项（Chromium 系 Bookmarks JSON） */
export interface BrowserBookmark {
  name: string
  target: string
  folder: string
  browser: string
}

/** 各浏览器配置文件（profile 目录）的原始书签条数（去重前），解释「x-hub 计数 ≠ 浏览器收藏夹计数」 */
export interface BrowserProfileStat {
  browser: string
  /** 配置目录名（Default / Profile 3…） */
  profile: string
  count: number
}

/** 书签扫描结果：条目 + 数量口径（重复合并 / 无效跳过 / 超限截断） */
export interface BrowserBookmarkScan {
  items: BrowserBookmark[]
  profiles: BrowserProfileStat[]
  duplicates: number
  skipped: number
  truncated: number
}

export interface SystemInfo {
  cpuUsage: number
  memUsedMb: number
  memTotalMb: number
  memPercent: number
  /** 上行速率（字节/秒） */
  netUpload: number
  /** 下行速率（字节/秒） */
  netDownload: number
  /** 上行 + 下行合计速率（字节/秒） */
  netTotalSpeed: number
  /** 总流量：应用启动以来收发累计（字节），重启归零、断网不回跳（后端按网卡基线折算） */
  netTotalTraffic: number
  /** 逻辑 CPU 线程数 */
  cpuThreads: number
}

/** 知识库问答范围（chat_sessions.kb_scope 与 send_agent_message 的 kb 参数共用） */
export type KbScope =
  | { kind: 'all'; id?: number | null }
  | { kind: 'collection'; id: number }
  | { kind: 'document'; id: number }
  | { kind: 'documents'; ids: number[] }

export interface KbAskArgs {
  scope: KbScope
}

export interface KbCollection {
  id: number
  name: string
  color: string
  sortOrder: number
  createdAt: string
  updatedAt: string
  documentCount: number
}

export type KbDocumentStatus = 'queued' | 'parsing' | 'indexing' | 'ready' | 'needs_ocr' | 'failed'

export interface KbDocument {
  id: number
  collectionId: number | null
  collectionName: string | null
  title: string
  sourceKind: 'file' | 'url' | 'note' | string
  sourceUrl: string
  sourceNoteId: number | null
  filePath: string
  mime: string
  ext: string
  sizeBytes: number
  pageCount: number | null
  contentHash: string
  status: KbDocumentStatus | string
  error: string
  chunkCount: number
  isFavorite: boolean
  vectorState: 'none' | 'pending' | 'ready' | 'failed' | 'stale' | string
  vectorError: string
  contextState: 'none' | 'pending' | 'ready' | 'failed' | 'stale' | string
  contextError: string
  progress: number
  createdAt: string
  updatedAt: string
  indexedAt: string | null
}

export interface KbChunk {
  id: number
  documentId: number
  ord: number
  page: number | null
  heading: string
  text: string
  charLen: number
  parentId: number | null
  isParent: boolean
  contextPrefix: string
}

export interface KbDocumentDetail {
  document: KbDocument
  chunks: KbChunk[]
}

export interface KbOverview {
  docCount: number
  chunkCount: number
  collectionCount: number
  lastIndexedAt: string | null
  statusCounts: Record<string, number>
}

export interface KbAddDuplicate {
  source: string
  documentId: number
  title: string
}

export interface KbAddError {
  source: string
  error: string
}

export interface KbAddResult {
  docIds: number[]
  duplicates: KbAddDuplicate[]
  errors: KbAddError[]
}

export interface KbImportableNote {
  id: number
  title: string
  updatedAt: string
  snippet: string
}

export interface KbResolvedChunk {
  chunkId: number
  documentId: number
  title: string
  sourceKind: string
  ext: string
  page: number | null
  heading: string
  parentId: number | null
  excerpt: string
}

export interface EmbeddingSettingsView {
  providerName: string
  baseUrl: string
  model: string
  dim: number | null
  hasApiKey: boolean
  configured: boolean
  ready: boolean
}

export interface EmbeddingInput {
  providerName: string
  baseUrl: string
  model: string
  apiKey: string
  dim?: number | null
}

export interface EmbeddingTestResult {
  ok: boolean
  dim: number | null
  error: string | null
}

export interface RerankSettingsView {
  providerName: string
  baseUrl: string
  model: string
  hasApiKey: boolean
  configured: boolean
}

export interface RerankInput {
  providerName: string
  baseUrl: string
  model: string
  apiKey: string
}

export interface RerankTestResult {
  ok: boolean
  count: number | null
  error: string | null
}

export interface KbVectorStatus {
  configured: boolean
  ready: boolean
  hasKey: boolean
  model: string
  dim: number | null
  pendingDocs: number
  staleDocs: number
  failedDocs: number
  noneDocs: number
  missingDocs: number
  totalDocs: number
  readyDocs: number
  vectorsReady: boolean
  hybridAvailable: boolean
  lastError: string | null
  rerankConfigured: boolean
}

export interface KbEnhancementStatus {
  parentChildEnabled: boolean
  contextEnabled: boolean
  contextModel: string
  layoutMismatchDocs: number
  contextOffMismatchDocs: number
  contextPendingDocs: number
  contextFailedDocs: number
  contextReadyDocs: number
  contextMissingDocs: number
  /** 最近一条上下文前缀生成失败原因（空 = 无） */
  contextError?: string
}

export interface KbSearchHit {
  chunkId: number
  documentId: number
  title: string
  sourceKind: string
  ext: string
  page: number | null
  heading: string
  text: string
  context: string | null
  parentId: number | null
  score: number
  rrf: number
  keywordRrf: number
  keywordScore: number | null
  vectorScore: number | null
  vectorRank: number | null
  rerankScore: number | null
  via: 'fts' | 'vector' | 'both' | string
}

export interface KbSearchOutcome {
  hits: KbSearchHit[]
  mode: 'keyword' | 'hybrid' | string
  rerank: 'skipped' | 'applied' | 'failed' | string
  degraded: string[]
  scopeTotalDocs: number
  hitDocs: number
  candidateCount: number
  elapsedMs: number
  limit: number
  queries: string[]
  scopeLabel: string
  semanticQuery: string | null
  embeddingConfigured: boolean
  vectorCandidates: number
}

/** AI 助手工作区（ADR 0018）：一个用户指定的目录 + 归属它的会话；默认工作区常驻不可删 */
export interface Workspace {
  id: number
  name: string
  /** canonicalize 后的绝对路径 */
  path: string
  is_default: boolean
  /** 目录当前是否存在（后端现查；false 时会话发消息会报错并给「重新定位 / 重建目录」出口） */
  dir_exists: boolean
  created_at: string
  updated_at: string
}

export interface ChatSession {
  id: number
  title: string
  /** 所属工作区：创建时固定、不可移动（ADR 0018） */
  workspace_id: number
  model_name: string
  created_at: string
  updated_at: string
  /** 会话级累计 token（输入 / 输出 / 缓存读取 / 推理） */
  tokens_input: number
  tokens_output: number
  tokens_cache_read: number
  tokens_reasoning: number
  /** 会话级累计生成耗时（毫秒），用于计算 TPS */
  elapsed_ms: number
  /** 知识库问答范围 JSON（null=普通对话；有值=开 + 范围） */
  kb_scope?: string | null
  /** 会话类型：'chat' = 普通对话（绑定工作区）；'kb' = 知识库问答专用会话（不注入工作区上下文） */
  kind?: string
  /** 会话级推理等级：'' = 跟随模型配置；'off' | 'low' | 'medium' | 'high' = 覆盖模型思考模式 */
  thinking_mode?: string
  /** 最近一次模型调用的输入 token 数（含缓存；0 = 尚无）——上下文比例 = 它 / 模型窗口 */
  last_input_tokens?: number
  /** 最近一次请求中工具占用的上下文（估算 tokens：工具定义 schema + 历史工具调用与结果） */
  last_tool_context_tokens?: number
  /** 长会话压缩：更早 turn 的结构化摘要（空 = 未压缩过）；对话流顶部渲染为可展开的分隔卡片。
   *  2027-01-01 起实际是速记「AI 记忆」里会话记忆笔记的**当前内容**（用户可编辑；后端 get_session 读出时覆盖），
   *  笔记被删时退回列里的摘要副本——前端零改动，卡片里看到的就是笔记 */
  compacted_summary: string
  /** 已被摘要覆盖到的消息边界：id ≤ 它的消息不再进模型上下文（0 = 无；库里完整保留、界面照常显示） */
  compacted_before_msg_id: number
}

export interface ChatMessage {
  id: number
  session_id: number
  /** 一次用户输入 = 一个 turn；时间线 UI 按它分组（M2+M3 起） */
  turn_id?: string | null
  role: 'user' | 'assistant' | 'tool'
  content: string
  /** assistant 消息携带的工具调用请求（JSON 数组文本） */
  tool_calls?: string | null
  tool_call_id?: string | null
  tool_name?: string | null
  tool_status?: 'ok' | 'error' | 'denied' | 'cancelled' | null
  /** 隐藏消息（ADR 0018 缓存优化）：进模型上下文但界面不显示（每回合的时间 reminder）；后端列表接口已过滤，正常拿不到 */
  hidden?: boolean
  /** 附件 JSON 数组文本 `[ChatAttachment]`（ADR 0018）：图片走 image_url 内联，文本拼进正文 */
  attachments?: string
  /** 结构化附加数据 JSON（目前只有 tool 消息用）：写删工具的 FileChange，重开会话按 turn 还原产物卡片 */
  meta?: string | null
  /** 推理模型的思维链（assistant 消息）：界面渲染为「思考过程」折叠块；不进模型上下文 */
  reasoning?: string | null
  created_at: string
}

/** 工作区文件改动（回合产物）：写删工具成功时由后端产出；回合内按文件聚合，随 TurnDone 推送并落 tool 消息 meta */
export interface FileChange {
  /** 相对工作区根的路径（/ 分隔） */
  path: string
  /** 绝对路径（界面打开用；聚合判同文件） */
  abs: string
  kind: 'created' | 'modified' | 'deleted' | 'moved'
  added: number
  removed: number
  /** moved 的原路径（相对根） */
  from?: string
  /** moved 的原绝对路径：聚合判重的第二把钥匙（先按 abs 找，找不到再按它找） */
  fromAbs?: string
}

/** 对话附件（ADR 0018）：已复制到数据根 chat-attachments/<session>/，path 是落盘绝对路径 */
export interface ChatAttachment {
  name: string
  /** image（png / jpg / jpeg / webp / gif）或 text */
  kind: 'image' | 'text' | string
  size: number
  path: string
}

export interface ChatModelConfig {
  id: string
  name: string
  base_url: string
  model: string
  api_key: string
  is_default: boolean
  has_api_key: boolean
  provider_name?: string
  /** 支持图片输入（ADR 0018）：识图模型手动勾选；未开启时发图片附件会被拦下提示 */
  supports_vision?: boolean
  /** 思考模式：''（默认，不传推理参数）/ 'off'（关闭）/ 'low' | 'medium' | 'high'（推理强度） */
  thinking_mode?: string
  /** 附加请求体 JSON（高级项）：对象字符串，合并进 /chat/completions 请求体（核心字段不可覆盖） */
  extra_body?: string
  /** 模型上下文窗口（tokens）：0 = 未填（用全局压缩阈值）；>0 时按窗口自动换算压缩阈值 */
  context_window_tokens?: number
  /** 模型类型：chat（默认，聊天用）/ embedding（向量模型）/ rerank（重排模型） */
  model_type?: string
}

/** 平台免费额度在界面上的单一入口名（与后端 `chat.rs::PLATFORM_ENTRY_NAME` 是同一个值，改动需两端同步） */
export const PLATFORM_ENTRY_NAME = 'x-hub 平台'

/** 供应商预设（后台 /admin/ai/provider-presets 可配；客户端拉取失败时回落内置清单） */
export interface ProviderPreset {
  name: string
  baseUrl: string
  /** 申请 API Key 的指引页（空 = 不显示「获取 Key」入口） */
  keyGuideUrl: string
  /** 备注说明（如免费额度、计费方式），空 = 无 */
  note: string
}

/** 是否平台额度条目（写入时定死 `platform:` 前缀；旧条目可能只有 provider_name 标识，一并认） */
export function isPlatformModel(m: ChatModelConfig): boolean {
  return m.id.startsWith('platform:') || (m.provider_name ?? '').trim() === PLATFORM_ENTRY_NAME
}

/** 一轮对话的 token 用量（agent 多轮工具循环为全部模型调用之和；字段与后端 ChatUsage 对齐） */
export interface ChatUsage {
  input: number
  output: number
  cache_read: number
  reasoning: number
}

export type ChatStreamEvent =
  | { type: 'chunk'; content: string }
  /** 推理模型的思维链增量：与正文分通道，界面实时渲染为「思考过程」 */
  | { type: 'reasoning'; content: string }
  | { type: 'done'; message: ChatMessage; session: ChatSession }
  /** 出错 / 中断；fileChanges = 中断前工具已改动的文件（agent 路径才带，普通对话无） */
  | { type: 'error'; message: string; partial: string; fileChanges?: FileChange[] }
  // ---- Agent 循环事件（#t44；工具卡片/时间线/审批卡片的渲染在 #t46）----
  /** 回合已开始（turn_id 后端生成，开工即推）：停止键据此立刻可用 */
  | { type: 'turnStart'; turnId: string }
  /** 长会话自动压缩已执行（2026-12-30）：更早 turns 已摘要化，时间线顶部渲染分隔卡片（可展开看摘要） */
  | { type: 'compacted'; turnId: string; summary: string; turns: number }
  /** 任务清单变更（ADR 0018）：内存态清单全量快照，时间线顶部渲染进度块 */
  | { type: 'tasks'; tasks: ChatTask[] }
  /** 模型发起的工具调用已获准执行 */
  | {
      type: 'toolCall'
      turnId: string
      callId: string
      name: string
      /** 模型产出的参数 JSON 原文 */
      args: string
      /** read / write / dangerous */
      level: string
    }
  /** 工具执行完毕（detail 为回给模型的完整结果，UI 折叠展示） */
  | { type: 'toolResult'; callId: string; ok: boolean; summary: string; detail: string }
  /** Ask 档等待用户确认；用 respondAgentApproval(callId, once|always|deny) 回答 */
  | {
      type: 'approvalRequest'
      turnId: string
      callId: string
      name: string
      args: string
      level: string
    }
  /** 一轮对话（turn）收尾：最终回复已落库，usage 为全部模型调用之和 */
  | {
      type: 'turnDone'
      turnId: string
      message: ChatMessage
      session: ChatSession
      usage: ChatUsage
      toolCount: number
      /** 回合耗时（毫秒）：状态行「用时 N 分 N 秒」 */
      elapsedMs: number
      /** 本回合改动过的工作区文件（已按文件聚合）：产物卡片；后端空时不输出该键 */
      fileChanges?: FileChange[]
    }

/** 任务清单项（ADR 0018）：模型用 task_create / task_update 维护，回合内有效、不落库 */
export interface ChatTask {
  id: number
  title: string
  status: 'pending' | 'in_progress' | 'done'
  /** 后端 TaskItem 以 camelCase 序列化（parentId） */
  parentId: number | null
}

/** 挂起中的审批快照（listAgentApprovals 返回；字段与 approvalRequest 事件一致） */
export interface AgentApprovalAsk {
  sessionId: number
  turnId: string
  callId: string
  name: string
  args: string
  /** read / write / dangerous */
  level: string
}

// ---- 云同步（docs/sync-protocol.md：E2EE，口令只在设备本地派生）----

/** sync_status 首屏总状态 */
export interface SyncStatus {
  paired: boolean
  keyReady: boolean
  spaceId: string | null
  deviceId: string | null
  pullSeq: number
  /** outbox 待推条数 */
  pending: number
  keyVersion: number
}

/** sync_cloud_stats：云端空间占用（/sync/state；只给「同步空间」统计展示用） */
export interface SyncCloudStats {
  /** 空间内记录总数（含墓碑，服务端口径） */
  recordCount: number
  /** 密文载荷总字节数（含墓碑、不含图片资产） */
  bytes: number
  /** 按实体的未删除记录统计；旧服务端没有此字段 = null，前端回退本机计数 */
  entityStats: Record<string, { count: number; bytes: number }> | null
}

/** GET /sync/devices 的设备行（created_at / last_seen_at 为 ms；last_seen_at null = 从未连接） */
export interface SyncDeviceInfo {
  id: string
  kind: 'desktop' | 'mini' | string
  name: string
  created_at: number
  last_seen_at: number | null
}

/** sync_now 一轮结果（applied = 远端落库条数，pushed = 本端推送成功条数） */
export interface SyncNowResult {
  applied: number
  pushed: number
  failed: number
  /** 服务端按条拒收、已跳过 outbox 的条目数（数据本身不可接受，重试也不会成功） */
  rejected?: number
  /** 本轮上传的图片张数 */
  assets?: number
  /** 本轮下载回来的图片张数（换机/重装后补齐本地缺失的图） */
  assetsDownloaded?: number
  /** 本地版本比远端新、已重新标脏并在本轮推回云端的条数（旧版后端不返回此键） */
  localNewer?: number
  /** 本轮因载荷 schema 升级而全量重推的条数（协议加新键后给云端存量补字段，只发生一次；旧版后端不返回此键） */
  repushed?: number
}

/** sync_poll_pairing：pending / completed / expired / cancelled */
export interface SyncPairingPoll {
  status: string
  deviceName: string | null
}

export const isTauri = () => typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window

export const tauriApi = {
  getInitialData: () => invoke<InitialData>('get_initial_data'),
  /** 速达资源全量清单（resources-changed 刷新用） */
  listResources: () => invoke<Resource[]>('list_resources'),
  /** 轻量配置读取（AI 对话独立窗唤起用）：只拉 config，不拉九类业务数据 */
  getUiConfig: () => invoke<AppConfig>('get_ui_config'),
  createResource: (payload: {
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
    /** 仅 kind=app：命令模式（target/args 走系统 Shell，issue #57） */
    isCommand?: boolean
    /** 仅 kind=app：允许多开（跳过「已运行则调度前台」，issue #64） */
    allowMulti?: boolean
  }) => invoke<Resource>('create_resource', {
    kind: payload.kind,
    name: payload.name,
    target: payload.target,
    category: payload.category ?? null,
    icon: payload.icon ?? null,
    args: payload.args ?? null,
    zoneId: payload.zoneId ?? null,
    description: payload.description ?? null,
    remark: payload.remark ?? null,
    remarkLabel: payload.remarkLabel ?? null,
    isCommand: payload.isCommand ?? null,
    allowMulti: payload.allowMulti ?? null,
  }),
  updateResource: (payload: {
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
    /** 仅 kind=app：命令模式；不传 = 保持原值（避免扩展/内部写入误清标记） */
    isCommand?: boolean
    /** 仅 kind=app：允许多开；不传 = 保持原值 */
    allowMulti?: boolean
  }) => invoke<Resource>('update_resource', {
    id: payload.id,
    kind: payload.kind,
    name: payload.name,
    target: payload.target,
    category: payload.category ?? null,
    icon: payload.icon ?? null,
    args: payload.args ?? null,
    zoneId: payload.zoneId ?? null,
    description: payload.description ?? null,
    remark: payload.remark ?? null,
    remarkLabel: payload.remarkLabel ?? null,
    isCommand: payload.isCommand ?? null,
    allowMulti: payload.allowMulti ?? null,
  }),
  deleteResource: (id: number) => invoke<void>('delete_resource', { id }),
  getResourceRemark: (resourceId: number) =>
    invoke<string | null>('get_resource_remark', { resourceId }),
  reorderResources: (ids: number[]) => invoke<void>('reorder_resources', { ids }),
  launchResource: (id: number) => invoke<void>('launch_resource', { id }),
  launchResourceAsAdmin: (id: number) => invoke<void>('launch_resource_as_admin', { id }),
  revealResourceInExplorer: (id: number) => invoke<void>('reveal_resource_in_explorer', { id }),
  listInstalledBrowsers: () => invoke<InstalledBrowser[]>('list_installed_browsers'),
  openUrlWithBrowser: (id: number, browserExe: string) =>
    invoke<void>('open_url_with_browser', { id, browserExe }),
  // ---- 速达小类（ADR 0012）----
  listSubcategories: () => invoke<ResourceSubcategory[]>('list_subcategories'),
  createSubcategory: (kind: 'app' | 'web' | 'file', name: string) =>
    invoke<ResourceSubcategory>('create_subcategory', { kind, name }),
  renameSubcategory: (id: number, name: string) =>
    invoke<void>('rename_subcategory', { id, name }),
  deleteSubcategory: (id: number) => invoke<void>('delete_subcategory', { id }),
  reorderSubcategories: (kind: 'app' | 'web' | 'file', ids: number[]) =>
    invoke<void>('reorder_subcategories', { kind, ids }),
  setDefaultSubcategory: (id: number) => invoke<void>('set_default_subcategory', { id }),
  // ---- 速达分区（「全部」tab 自定义成组陈列，独立于小类）----
  listZones: () => invoke<ResourceZone[]>('list_zones'),
  createZone: (name: string) => invoke<ResourceZone>('create_zone', { name }),
  renameZone: (id: number, name: string) => invoke<void>('rename_zone', { id, name }),
  deleteZone: (id: number) => invoke<void>('delete_zone', { id }),
  reorderZones: (ids: number[]) => invoke<void>('reorder_zones', { ids }),
  /** 调整单个分区框尺寸（卡片格数 1..=12；拖拽缩放已按格吸附，这里落最终值） */
  resizeZone: (id: number, cols: number, rows: number) =>
    invoke<void>('resize_zone', { id, cols, rows }),
  /** 统一设置全部分区尺寸（顶部「分区尺寸」选择器，issue #62）：一条 UPDATE 全部改 */
  resizeAllZones: (cols: number, rows: number) =>
    invoke<void>('resize_all_zones', { cols, rows }),
  /** 设置分区级图标缩放覆盖（issue #37）；scale=null 清除覆盖、跟随全局 suda_icon_scale */
  setZoneScale: (id: number, scale: number | null) =>
    invoke<void>('set_zone_scale', { id, scale }),
  /** 批量改分区归属（右键移动/删分区撤销），不动 sort_order；zoneId=null 移回未分区 */
  setResourcesZone: (ids: number[], zoneId: number | null) =>
    invoke<void>('set_resources_zone', { ids, zoneId }),
  /** 分区模式拖拽的原子写回：entries 顺序即全表新 sort_order，每项携带目标分区 */
  reorderResourcesZoned: (entries: { id: number; zoneId: number | null }[]) =>
    invoke<void>('reorder_resources_zoned', { entries }),
  setSudaWebOpenMode: (mode: 'panel' | 'window' | 'system') =>
    invoke<string>('set_suda_web_open_mode', { mode }),
  // ---- 速达「应用内打开网页」（ADR 0011）----
  /** 独立浏览器窗口池：按资源 id 打开（后端校验 Web 类型 + http/https 并写最近使用） */
  sudaBrowserOpen: (id: number) => invoke<SudaOpenResult>('suda_browser_open', { id }),
  sudaBrowserOpenUrl: (url: string) => invoke<SudaOpenResult>('suda_browser_open_url', { url }),
  sudaBrowserOpenTab: (slot: number, url: string) =>
    invoke<void>('suda_browser_open_tab', { slot, url }),
  sudaBrowserActivateTab: (slot: number, index: number) =>
    invoke<void>('suda_browser_activate_tab', { slot, index }),
  sudaBrowserCloseTab: (slot: number, index: number) =>
    invoke<void>('suda_browser_close_tab', { slot, index }),
  sudaBrowserClose: (slot: number) => invoke<void>('suda_browser_close', { slot }),
  sudaBrowserNavigate: (slot: number, url: string) =>
    invoke<void>('suda_browser_navigate', { slot, url }),
  sudaBrowserBack: (slot: number) => invoke<void>('suda_browser_back', { slot }),
  sudaBrowserForward: (slot: number) => invoke<void>('suda_browser_forward', { slot }),
  sudaBrowserReload: (slot: number) => invoke<void>('suda_browser_reload', { slot }),
  sudaBrowserOpenSystem: (slot: number) => invoke<void>('suda_browser_open_system', { slot }),
  sudaBrowserChromeHeight: (slot: number, height: number) =>
    invoke<void>('suda_browser_chrome_height', { slot, height }),
  sudaBrowserState: (slot: number) => invoke<SudaSlotState>('suda_browser_state', { slot }),
  sudaBrowserSlots: () => invoke<SudaSlotSummary[]>('suda_browser_slots'),
  /** 主窗内嵌面板：按资源 id 打开（后端校验 + 写最近使用），bounds 为逻辑 px */
  sudaPanelShow: (id: number, x: number, y: number, w: number, h: number) =>
    invoke<void>('suda_panel_show', { id, x, y, w, h }),
  sudaPanelBounds: (x: number, y: number, w: number, h: number) =>
    invoke<void>('suda_panel_bounds', { x, y, w, h }),
  sudaPanelHide: () => invoke<void>('suda_panel_hide'),
  sudaPanelNavigate: (url: string) => invoke<void>('suda_panel_navigate', { url }),
  sudaPanelBack: () => invoke<void>('suda_panel_back'),
  sudaPanelForward: () => invoke<void>('suda_panel_forward'),
  sudaPanelReload: () => invoke<void>('suda_panel_reload'),
  createNote: (title: string) => invoke<Note>('create_note', { title }),
  /** 新建笔记（速记视图口径）：一次性落文件夹/来源/初始正文，folderId=null=树根 */
  createNoteIn: (title: string, content: string, folderId: number | null, sourceUrl: string) =>
    invoke<Note>('create_note_in', {
      title,
      content,
      folderId: folderId ?? null,
      sourceUrl,
    }),
  /** 新建表格笔记（速记「表格」形态）：url 为 importNoteSheet 返回的 xhub-sheet 协议 URL */
  createSheetNote: (title: string, url: string, folderId: number | null) =>
    invoke<Note>('create_sheet_note', { title, url, folderId: folderId ?? null }),
  updateNote: (id: number, title: string, content: string) =>
    invoke<Note>('update_note', { id, title, content }),
  deleteNote: (id: number) => invoke<void>('delete_note', { id }),
  listNotes: () => invoke<Note[]>('list_notes'),
  getNote: (noteId: number) => invoke<Note | null>('get_note', { noteId }),
  // ---- 速记改造：回收站 / 文件夹树 / 图片 GC / 双链 ----
  trashNote: (id: number) => invoke<void>('trash_note', { id }),
  restoreNote: (id: number) => invoke<void>('restore_note', { id }),
  purgeNote: (id: number) => invoke<void>('purge_note', { id }),
  purgeExpiredNotes: () => invoke<{ purged: number }>('purge_expired_notes'),
  listTrashedNotes: () => invoke<Note[]>('list_trashed_notes'),
  listNoteFolders: () => invoke<NoteFolder[]>('list_note_folders'),
  createNoteFolder: (name: string, parentId: number | null) =>
    invoke<NoteFolder>('create_note_folder', { name, parentId: parentId ?? null }),
  renameNoteFolder: (id: number, name: string) =>
    invoke<void>('rename_note_folder', { id, name }),
  deleteNoteFolder: (id: number) => invoke<void>('delete_note_folder', { id }),
  reorderNoteFolders: (moves: { id: number; parent_id: number | null; sort_order: number }[]) =>
    invoke<void>('reorder_note_folders', { moves }),
  setNoteFolder: (noteId: number, folderId: number | null) =>
    invoke<void>('set_note_folder', { noteId, folderId: folderId ?? null }),
  /** 笔记组内拖拽排序：ids 顺序即目标分组（文件夹/树根）的完整新顺序 */
  reorderNoteOrders: (ids: number[]) => invoke<void>('reorder_note_orders', { ids }),
  /** 设置/清除笔记自定义树图标（emoji；icon=null 恢复默认） */
  setNoteIcon: (id: number, icon: string | null) => invoke<void>('set_note_icon', { id, icon }),
  /** 一键清空回收站（不可恢复，调用方先确认），返回清除条数 */
  purgeAllTrashedNotes: () => invoke<number>('purge_all_trashed_notes'),
  gcOrphanNoteImages: (dryRun: boolean) =>
    invoke<NoteImageGcReport>('gc_orphan_note_images', { dryRun }),
  getNoteLinks: (noteId: number) => invoke<NoteLinks>('get_note_links', { noteId }),
  rebuildNoteLinks: () => invoke<void>('rebuild_note_links'),
  // ---- 速记导出/导入（限自有产物） ----
  exportNotes: (dir: string) =>
    invoke<{ exported: number; images: number; failed: string[]; dir: string; cancelled?: boolean }>('export_notes', { dir }),
  /** 随手导出单条：format = markdown | html | pdf（html/pdf 需传前端渲染好的 bodyHtml） */
  exportNoteFile: (id: number, path: string, format: 'markdown' | 'html' | 'pdf', bodyHtml?: string) =>
    invoke<{ exported: number; failed: string[]; dir: string }>('export_note_file', {
      id,
      path,
      format,
      bodyHtml: bodyHtml ?? null,
    }),
  /**
   * 随手导出表格笔记为 Excel（.xlsx，弹窗仅表格笔记出现）：
   * excelB64 = null 时 Rust 直拷落盘的 xlsx 原文件（保真最高）；
   * csv 落盘的表格由前端转成 xlsx 字节后传 base64（见 noteSheet.sheetExcelExportB64）。
   */
  exportNoteSheet: (id: number, path: string, excelB64: string | null) =>
    invoke<{ exported: number; failed: string[]; dir: string }>('export_note_sheet', {
      id,
      path,
      excelB64,
    }),
  /**
   * 整夹导出：merged=false 落 <dir>/<文件夹名>/，每条一个文件（dir 为所选目录）；
   * merged=true（弹窗勾「合并为一个文件」）时 dir 为目标**文件**路径，子树笔记合并写进同一文件。
   * 批量 PDF 逐条 emit note-export-progress（合并 PDF 整篇一次渲染，无逐条进度）。
   */
  exportNotesOfFolder: (
    folderId: number,
    dir: string,
    format: 'markdown' | 'html' | 'pdf',
    bodies: { id: number; html: string }[],
    merged: boolean,
  ) =>
    invoke<{ exported: number; images: number; failed: string[]; dir: string; cancelled: boolean }>(
      'export_notes_of_folder',
      { folderId, dir, format, bodies, merged },
    ),
  /** 取消正在进行的整夹导出（幂等） */
  exportNotesCancel: () => invoke<void>('export_notes_cancel'),
  importNotes: (dir: string, opts?: { overwrite?: boolean }) =>
    invoke<{ imported: number; skipped: number; failed: string[]; cancelled: boolean }>('import_notes', {
      dir,
      opts: opts ?? { overwrite: false },
    }),
  importNotesCancel: () => invoke<void>('import_notes_cancel'),
  searchAll: (keyword: string) => invoke<SearchResult>('search_all', { keyword }),
  // ---- 全局搜索浮窗（label `search`：热键直达、不唤起主窗）----
  searchWindowToggle: () => invoke<void>('search_window_toggle'),
  searchWindowHide: () => invoke<void>('search_window_hide'),
  /** 浮窗当前可见性（页面就绪后拉取，补建窗瞬间推丢的 shown 事件） */
  searchWindowIsVisible: () => invoke<boolean>('search_window_is_visible'),
  /** 打开一条搜索结果资源：程序/文件/独立窗网页就地启动（主窗不出现）；
   *  软件内面板模式网页由后端亮主窗并派发 open-suda-web-panel */
  searchOpenResource: (id: number) => invoke<void>('search_open_resource', { id }),
  searchOpenNote: (id: number) => invoke<void>('search_open_note', { id }),
  searchOpenTodo: (id: number) => invoke<void>('search_open_todo', { id }),
  /** 打开一条设置项搜索结果：后端亮主窗并派发 open-search-settings（主窗切到对应设置分区） */
  searchOpenSettings: (section: string) => invoke<void>('search_open_settings', { section }),
  /** 打开一条扩展搜索结果：后端亮主窗并派发 open-search-extension（主窗按打开方式分流） */
  searchOpenExtension: (id: string) => invoke<void>('search_open_extension', { id }),
  listTodos: () => invoke<Todo[]>('list_todos'),
  createTodo: (title: string, parentId?: number | null, createdAt?: string) =>
    invoke<Todo>('create_todo', {
      title,
      parentId: parentId ?? null,
      // 撤销恢复时保留原创建时间，避免恢复项排到最新位置
      createdAt: createdAt ?? null,
    }),
  toggleTodo: (id: number) => invoke<Todo>('toggle_todo', { id }),
  /** 行内改名（priority 已退役：圆点改象限走 setTodoQuadrant） */
  updateTodo: (id: number, title: string) => invoke<Todo>('update_todo', { id, title }),
  /** 四象限归置（圆点点击 / 象限拖拽改写）：1=重要紧急 / 2=重要不紧急 / 3=不重要紧急 / 4=不重要不紧急 */
  setTodoQuadrant: (id: number, quadrant: number) =>
    invoke<Todo>('set_todo_quadrant', { id, quadrant }),
  deleteTodo: (id: number) => invoke<void>('delete_todo', { id }),
  // ---------- 待办附件 ----------
  /** 全量附件清单（随待办列表一次拉齐建映射；exists 已现查） */
  listAllTodoAttachments: () => invoke<TodoAttachment[]>('list_all_todo_attachments'),
  /** 从磁盘选图导入（Rust 读文件收编进桶） */
  importTodoImageFile: (todoId: number, path: string) =>
    invoke<TodoAttachment>('import_todo_image_file', { todoId, path }),
  /** 新建待办暂存图片：读图返回 base64，不落盘不建行 */
  stageTodoImage: (path: string) => invoke<TodoImageStaged>('stage_todo_image', { path }),
  /** 粘贴 / 拖入的图片 Blob（base64）导入 */
  addTodoImageData: (todoId: number, dataB64: string, ext: string) =>
    invoke<TodoAttachment>('add_todo_image_data', { todoId, dataB64, ext }),
  /** 文件按原路径引用附加（不复制副本） */
  attachTodoFile: (todoId: number, path: string) =>
    invoke<TodoAttachment>('attach_todo_file', { todoId, path }),
  removeTodoAttachment: (attachmentId: number) =>
    invoke<void>('remove_todo_attachment', { attachmentId }),
  /** 系统打开附件（按 id 查库取路径；失效如实报错） */
  openTodoAttachment: (attachmentId: number) =>
    invoke<void>('open_todo_attachment', { attachmentId }),
  revealTodoAttachment: (attachmentId: number) =>
    invoke<void>('reveal_todo_attachment', { attachmentId }),
  /** 删除撤销恢复：重建附件行 + 把 .trash 目录移回新待办桶 */
  restoreTodoAttachments: (newTodoId: number, oldTodoId: number, items: TodoAttachmentInput[]) =>
    invoke<TodoAttachment[]>('restore_todo_attachments', { newTodoId, oldTodoId, items }),
  scheduleTodo: (id: number, dueAt: number | null, remindAt: number | null) =>
    invoke<Todo>('schedule_todo', { id, dueAt, remindAt }),
  /** 设置提醒通知方式：不动提醒时刻、不重新武装已触发的提醒 */
  setTodoNotifyMode: (id: number, mode: string) =>
    invoke<Todo>('set_todo_notify_mode', { id, mode }),
  /** 待办拖拽排序：按传入顺序写入手动排序位（前端按分组计算完整顺序） */
  reorderTodoOrders: (ids: number[]) => invoke<void>('reorder_todo_orders', { ids }),
  /** 跨父拖拽：子待办改挂到另一个顶级父待办（或无子待办的一级改挂为子待办），并重写目标父下子项顺序 */
  moveTodoChild: (id: number, newParentId: number, orderedIds: number[]) =>
    invoke<Todo>('move_todo_child', { id, newParentId, orderedIds }),
  /** 子待办升回顶级（拖到列表空白处）：parent_id 与 sort_order 一并清空 */
  detachTodoChild: (id: number) => invoke<Todo>('detach_todo_child', { id }),
  /** 设置待办描述（轻量 Markdown） */
  setTodoDescription: (id: number, description: string) =>
    invoke<Todo>('set_todo_description', { id, description }),
  /** 置顶开关：置顶条目脱离日期分组，固定排在列表最顶部「置顶」区 */
  setTodoPinned: (id: number, pinned: boolean) =>
    invoke<Todo>('set_todo_pinned', { id, pinned }),
  /** 写入周期规则（整组 repeat_* 列一起写） */
  setTodoRepeat: (id: number, rule: RepeatRuleInput) =>
    invoke<Todo>('set_todo_repeat', {
      id,
      repeatMode: rule.mode,
      repeatEvery: rule.every,
      repeatUnit: rule.unit,
      repeatWeekdays: rule.weekdays,
      repeatMonthDay: rule.month_day,
      repeatMonthNth: rule.month_nth,
      repeatEndMode: rule.end_mode,
      repeatEndAt: rule.end_at,
      repeatCount: rule.count,
    }),
  /** 周期待办「完成本轮」：due_at 滚到下一个未来时刻、计数 +1、子待办复位 */
  completeTodoRecurring: (id: number) => invoke<Todo>('complete_todo_recurring', { id }),
  /** 撤销「完成本轮」：计数 −1，due_at 滚回上一个实例 */
  undoTodoRecurring: (id: number) => invoke<Todo>('undo_todo_recurring', { id }),
  /** 展开区间内的周期待办虚拟实例（规则只实现于 Rust 侧） */
  expandTodoOccurrences: (fromMs: number, toMs: number) =>
    invoke<TodoOccurrence[]>('expand_todo_occurrences', { fromMs, toMs }),
  listTodoTags: () => invoke<TodoTag[]>('list_todo_tags'),
  createTodoTag: (name: string, color?: string) =>
    invoke<TodoTag>('create_todo_tag', { name, color: color ?? null }),
  updateTodoTag: (id: number, name: string, color?: string) =>
    invoke<TodoTag>('update_todo_tag', { id, name, color: color ?? null }),
  deleteTodoTag: (id: number) => invoke<void>('delete_todo_tag', { id }),
  /** 全量设置某条待办的标签 */
  setTodoTags: (id: number, tagIds: number[]) =>
    invoke<void>('set_todo_tags', { id, tagIds }),
  listTodoTagLinks: () => invoke<TodoTagLink[]>('list_todo_tag_links'),
  listStickies: () => invoke<Sticky[]>('list_stickies'),
  getDetachedStickies: () => invoke<DetachedSticky[]>('get_detached_stickies'),
  saveSticky: (slot: number, content: string) =>
    invoke<Sticky>('save_sticky', { slot, content }),
  detachSticky: (slot: number) => invoke<DetachedSticky>('detach_sticky', { slot }),
  focusDetachedSticky: (slot: number) =>
    invoke<boolean>('focus_detached_sticky', { slot }),
  saveDetachedSticky: (slot: number, content: string) =>
    invoke<void>('save_detached_sticky', { slot, content }),
  toggleDetachedStickyPin: (slot: number, alwaysOnTop: boolean) =>
    invoke<void>('toggle_detached_sticky_pin', { slot, alwaysOnTop }),
  restoreDetachedSticky: (slot: number) =>
    invoke<number>('restore_detached_sticky', { slot }),
  deleteDetachedSticky: (slot: number) =>
    invoke<void>('delete_detached_sticky', { slot }),
  parseDroppedPath: (path: string) => invoke<DroppedAppInfo>('parse_dropped_path', { path }),
  scanInstalledApps: () => invoke<InstalledAppInfo[]>('scan_installed_apps'),
  /** 扫描用户桌面一层（不递归）：快捷方式/网页/应用/文件/文件夹 */
  scanDesktop: () => invoke<DesktopEntry[]>('scan_desktop'),
  /** 删除桌面上的快捷方式（仅 .lnk/.url，且必须是用户桌面直接子项）；返回删除数量 */
  deleteDesktopShortcuts: (paths: string[]) =>
    invoke<number>('delete_desktop_shortcuts', { paths }),
  /** 读取 Chromium 系浏览器书签（Chrome/Edge/Brave/Chromium），不读历史；dedupe=false 保留同一网址的重复条目 */
  scanBrowserBookmarks: (dedupe: boolean) =>
    invoke<BrowserBookmarkScan>('scan_browser_bookmarks', { dedupe }),
  /** 批量抓取网页图标（favicon）：返回 原样 target → 图标绝对路径（抓不到为 null）；同域名只抓一次 */
  fetchFavicons: (targets: string[]) =>
    invoke<Record<string, string | null>>('fetch_favicons', { targets }),
  getRunningProcesses: () => invoke<string[]>('get_running_processes'),
  importIconFile: (source: string) =>
    invoke<string | null>('import_icon_file', { source }),
  /** 手动修复图标缓存：全量检查速达自动提取的图标（手动导入/favicon 不动），
   *  重提模糊/鬼影缓存；返回 检查数 / 重提数 / 失败数（失败保留旧图） */
  sweepStaleIcons: () =>
    invoke<{ scanned: number; reextracted: number; failed: number }>('sweep_stale_icons'),
  /** 速达文件卡片的预览缩略图（issue #63）：返回本地缓存 PNG 绝对路径；
   *  没有缩略图 / 处理失败为 null（前端回退扩展名或类型图标，不弹错） */
  fileThumbnail: (path: string) => invoke<string | null>('file_thumbnail', { path }),
  importWallpaper: (source: string) =>
    invoke<string>('import_wallpaper', { source }),
  /** 清理壁纸目录中当前配置（亮/暗）均未引用的文件；前端先改配置再调用 */
  cleanupWallpapers: () => invoke<void>('cleanup_wallpapers'),
  /** 保存笔记图片（base64，不含 data: 前缀）：落盘 notes/images，返回 xhub-note 协议 URL */
  importNoteImage: (dataB64: string, ext: string) =>
    invoke<string>('import_note_image', { dataB64, ext }),
  /** 保存笔记表格文档（速记内嵌 Excel）：落盘 notes/files，返回展示名 + xhub-sheet 协议 URL */
  importNoteSheet: (dataB64: string, name: string) =>
    invoke<{ name: string; url: string }>('import_note_sheet', { dataB64, name }),
  /** 表格文档编辑结果写回（协议 URL 末段文件名，就地覆盖） */
  saveNoteSheet: (name: string, dataB64: string) =>
    invoke<void>('save_note_sheet', { name, dataB64 }),
  /** 复制笔记内嵌图片到系统剪贴板（xhub-note URL，后端按协议同款口径校验文件名） */
  copyNoteImage: (url: string) => invoke<void>('copy_note_image', { url }),
  inspectPath: (path: string) =>
    invoke<{ name: string; is_dir: boolean }>('inspect_path', { path }),
  listTags: () => invoke<Tag[]>('list_tags'),
  createTag: (name: string) => invoke<Tag>('create_tag', { name }),
  /** 笔记标签改名（内置标签后端拒绝，FORBIDDEN_BUILTIN/TAG_EXISTS 前缀报错） */
  renameTag: (id: number, name: string) => invoke<void>('rename_tag', { id, name }),
  deleteTag: (id: number) => invoke<void>('delete_tag', { id }),
  getNoteTags: (noteId: number) => invoke<Tag[]>('get_note_tags', { noteId }),
  setNoteTags: (noteId: number, tagIds: number[]) =>
    invoke<void>('set_note_tags', { noteId, tagIds }),
  listNoteTags: () => invoke<NoteTagRow[]>('list_note_tags'),
  /** 待办视图一键导出：Rust 侧弹保存对话框（绕过插件 ACL，dev/prod 行为一致），null = 用户取消。
   *  `filter` 决定对话框的类型过滤（按导出格式给），缺省 Markdown */
  pickSavePath: (defaultName: string, filter?: { name: string; ext: string }) =>
    invoke<string | null>('pick_save_path', {
      defaultName,
      filterName: filter?.name,
      filterExt: filter?.ext,
    }),
  /** 待办视图一键导出（Markdown）：内容前端按导出弹窗选项组装好，这里只写盘到保存对话框选定的路径 */
  exportTodos: (path: string, content: string) => invoke<void>('export_todos', { path, content }),
  /** 待办视图一键导出（Excel）：xlsx 字节 base64 过桥，Rust 侧解码写盘 */
  exportTodosFile: (path: string, dataB64: string) =>
    invoke<void>('export_todos_file', { path, dataB64 }),
  backupData: (targetDir: string) => invoke<string>('backup_data', { targetDir }),
  restoreData: (source: string) => invoke<void>('restore_data', { source }),
  getDataPath: () => invoke<DataPathInfo>('get_data_path'),
  changeDataDir: (newDir: string) => invoke<void>('change_data_dir', { newDir }),
  restartApp: () => invoke<void>('restart_app'),
  saveConfig: (config: AppConfig) => invoke<AppConfig>('save_config', { config }),
  setWindowAlwaysOnTop: (value: boolean) =>
    invoke<void>('set_window_always_on_top', { value }),
  setAlwaysOnTopConfig: (value: boolean) =>
    invoke<void>('set_always_on_top_config', { value }),
  getGlobalShortcut: () => invoke<string>('get_global_shortcut'),
  setGlobalShortcut: (value: string) => invoke<string>('set_global_shortcut', { value }),
  getRunAtStartup: () =>
    invoke<AutostartStatus>('get_run_at_startup'),
  setRunAtStartup: (enabled: boolean) => invoke<void>('set_run_at_startup', { enabled }),
  setSearchShortcut: (value: string) => invoke<string>('set_search_shortcut', { value }),
  setChatShortcut: (value: string) => invoke<string>('set_chat_shortcut', { value }),
  setNotesShortcut: (value: string) => invoke<string>('set_notes_shortcut', { value }),
  setShotShortcut: (value: string) => invoke<string>('set_shot_shortcut', { value }),
  /** 启用/禁用某个可自定义全局快捷键（禁用保留键值，只注销热键） */
  setShortcutEnabled: (
    kind: 'main' | 'clipboard' | 'search' | 'chat' | 'notes' | 'shot' | 'recorder',
    enabled: boolean,
  ) => invoke<void>('set_shortcut_enabled', { kind, enabled }),
  // ---- 截图 / GIF 录屏（recorder.rs；选区层启动预创建，控制条首次录制按需建窗） ----
  /** 唤起全屏选区层（mode：shot 框选松手即出图 / record 框选后设帧率时长再录） */
  recorderOpenOverlay: (mode: 'shot' | 'record') => invoke<void>('recorder_open_overlay', { mode }),
  /** 收起选区层（Esc 取消；只隐藏，窗口复用） */
  recorderCloseOverlay: () => invoke<void>('recorder_close_overlay'),
  /** 截图：框选区域采单帧 + 标注（画笔/矩形/圆形）合成，复制剪贴板（不落盘） */
  recorderShot: (region: RecRegion, annotations: CaptureAnnotation[]) =>
    invoke<CaptureShotResult>('recorder_capture_shot', { region, annotations }),
  /** 贴图（盯住）：同款采屏+剪贴板，图钉到选区原位置置顶展示 */
  recorderPinShot: (region: RecRegion, annotations: CaptureAnnotation[]) =>
    invoke<PinShotResult>('recorder_pin_shot', { region, annotations }),
  /** 贴图窗口拉取自己的截图 asset URL（挂载后调用） */
  recorderPinTake: () => invoke<string>('recorder_pin_take'),
  /** 贴图图片解码完成：通知后端此时才真正 show 窗口（避免先露空窗/旧图再换图） */
  recorderPinReveal: () => invoke<void>('recorder_pin_reveal'),
  /** 关闭贴图：清 slot + 删 pins 文件 + 收窗 */
  recorderPinClose: () => invoke<void>('recorder_pin_close'),
  /** 用户开始手动交互：停掉窗口自动识别跟随（选框交还用户） */
  recorderHoverLock: () => invoke<void>('recorder_hover_lock'),
  /** 开始 GIF 录制（fps 省略时用设置默认值 recorder_fps；maxSeconds 1-300） */
  recorderStart: (region: RecRegion, fps: number | null, maxSeconds: number) =>
    invoke<void>('recorder_start', { region, fps, maxSeconds }),
  /** 控制条前端监听已注册完成（按需建窗后等这个握手再发 recorder-control-start） */
  recorderControlReady: () => invoke<void>('recorder_control_ready'),
  /** 停止录制并编码 GIF（控制条留在已保存态） */
  recorderStop: () => invoke<RecorderResult>('recorder_stop'),
  /** 取消录制：丢弃数据并清临时文件 */
  recorderCancel: () => invoke<void>('recorder_cancel'),
  /** 在资源管理器/Finder 中定位产物文件 */
  recorderReveal: (path: string) => invoke<void>('recorder_reveal', { path }),
  getStartupHidden: () => invoke<boolean>('get_startup_hidden'),
  /** 右下角通知窗：前端上报内容高度→后端锚定工作区右下角并显示 */
  noticeReady: () => invoke<void>('notice_ready'),
  noticeLayout: (height: number) => invoke<void>('notice_layout', { height }),
  /** 通知队列清空后收起通知窗 */
  noticeDismiss: () => invoke<void>('notice_dismiss_window'),
  logClientError: (payload: ClientErrorPayload) =>
    invoke<void>('log_client_error', { message: payload.message, detail: payload.detail }),
  minimizeWindow: () => invoke<void>('minimize_window'),
  toggleMaximize: () => invoke<void>('toggle_maximize'),
  hideToTray: () => invoke<void>('hide_to_tray'),
  /** 重启 service 扩展的 Node 后端（「刷新」只重载 iframe，进程幂等复用不会重跑） */
  restartExtensionService: (extId: string) => invoke<number>('restart_extension_service', { extId }),
  // ---- 桌面悬浮球（ADR 0004，窗口几何恒定 + 椭圆命中区域/吸附/位置记忆均在 Rust 侧） ----
  floatingBallGetState: () => invoke<FloatingBallState>('floating_ball_get_state'),
  floatingBallSaveSettings: (
    enabled: boolean,
    autoHide: boolean,
    withMain: boolean,
    buttons: string[],
    idleSpin: boolean,
  ) =>
    invoke<void>('floating_ball_save_settings', {
      enabled,
      autoHide,
      withMain,
      buttons,
      idleSpin,
    }),
  floatingBallDragBegin: () => invoke<void>('floating_ball_drag_begin'),
  floatingBallDragCancel: () => invoke<void>('floating_ball_drag_cancel'),
  floatingBallExpand: (expanded: boolean) => invoke<void>('floating_ball_expand', { expanded }),
  floatingBallTrigger: (id: string) => invoke<void>('floating_ball_trigger', { id }),
  floatingBallContextMenu: () => invoke<void>('floating_ball_context_menu'),
  /** 前端失配自检兜底：携带视口 CSS 宽度，让 Rust 按「物理宽÷视口宽」实测缩放重算
   * 窗口几何（窗口 DPI 上下文过期时 GetDpiForWindow 也是旧值，只有视口实测可信） */
  floatingBallReapply: (viewportW: number) =>
    invoke<void>('floating_ball_reapply', { viewportW }),
  getThemeConfig: () => invoke<ThemeConfig>('get_theme_config'),
  getSystemInfo: () => invoke<SystemInfo>('get_system_info'),
  listSnippets: () => invoke<Snippet[]>('list_snippets'),
  createSnippet: (title: string, content: string, tags: string[] = []) =>
    invoke<Snippet>('create_snippet', { title, content, tags }),
  updateSnippet: (id: number, title: string, content: string, tags: string[] = []) =>
    invoke<Snippet>('update_snippet', { id, title, content, tags }),
  /** 全部提示词用过的标签名（去重）——管理弹窗顶部标签行 + 编辑时候选来源 */
  listSnippetTags: () => invoke<string[]>('list_snippet_tags'),
  deleteSnippet: (id: number) => invoke<void>('delete_snippet', { id }),
  toggleSnippetPin: (id: number) => invoke<Snippet>('toggle_snippet_pin', { id }),
  recordSnippetCopy: (id: number) => invoke<Snippet>('record_snippet_copy', { id }),
  togglePromptFloat: () => invoke<void>('toggle_prompt_float'),
  toggleTodoFloat: () => invoke<void>('toggle_todo_float'),
  toggleFloatPin: (label: string, alwaysOnTop: boolean) =>
    invoke<void>('toggle_float_pin', { label, alwaysOnTop }),
  listCountdowns: () => invoke<Countdown[]>('list_countdowns'),
  // ---- AI 对话 ----
  listChatSessions: () => invoke<ChatSession[]>('list_chat_sessions'),
  // ---- AI 助手工作区（ADR 0018）----
  listWorkspaces: () => invoke<Workspace[]>('list_workspaces'),
  createWorkspace: (p: { path: string; name?: string }) =>
    invoke<Workspace>('create_workspace', { path: p.path, name: p.name ?? null }),
  renameWorkspace: (id: number, name: string) => invoke<Workspace>('rename_workspace', { id, name }),
  /** 只删记录：目录与文件不动，其会话归入默认工作区 */
  deleteWorkspace: (id: number) => invoke<void>('delete_workspace', { id }),
  relocateWorkspace: (id: number, path: string) => invoke<Workspace>('relocate_workspace', { id, path }),
  openWorkspaceDir: (id: number) => invoke<void>('open_workspace_dir', { id }),
  /** 打开工作区内的某个文件（AI 助手产物卡片点击；后端限定路径必须在该工作区根内） */
  openWorkspaceFile: (workspaceId: number, path: string) => invoke<void>('open_workspace_file', { workspaceId, path }),
  /** 在文件资源管理器中显示工作区内的某个产物（不直接执行；给被查看白名单拦下的类型的安全出口） */
  revealWorkspaceFile: (workspaceId: number, path: string) =>
    invoke<void>('reveal_workspace_file', { workspaceId, path }),
  /** 默认工作区目录被删后的「重建目录」出口 */
  rebuildDefaultWorkspaceDir: () => invoke<Workspace>('rebuild_default_workspace_dir'),
  createChatSession: (payload?: { title?: string; modelName?: string; workspaceId?: number; kind?: string }) =>
    invoke<ChatSession>('create_chat_session', {
      title: payload?.title ?? null,
      modelName: payload?.modelName ?? null,
      workspaceId: payload?.workspaceId ?? null,
      kind: payload?.kind ?? null,
    }),
  deleteChatSession: (id: number) => invoke<void>('delete_chat_session', { id }),
  renameChatSession: (id: number, title: string) =>
    invoke<ChatSession>('rename_chat_session', { id, title }),
  setChatSessionModel: (id: number, modelName: string) =>
    invoke<ChatSession>('set_chat_session_model', { id, modelName }),
  /** 设置会话级知识库范围（null=关闭）；返回更新后的会话（含规范化后的 kb_scope JSON） */
  setChatSessionKbScope: (sessionId: number, kbScope: KbScope | null) =>
    invoke<ChatSession>('set_chat_session_kb_scope', { sessionId, kbScope }),
  /** 设置会话级推理等级（'' / null = 跟随模型配置；off / low / medium / high = 覆盖模型思考模式） */
  setChatSessionThinkingMode: (sessionId: number, thinkingMode: string | null) =>
    invoke<ChatSession>('set_chat_session_thinking_mode', { sessionId, thinkingMode }),
  listChatMessages: (sessionId: number) =>
    invoke<ChatMessage[]>('list_chat_messages', { sessionId }),
  sendChatMessage: (
    sessionId: number,
    content: string,
    onEvent: (e: ChatStreamEvent) => void,
  ) => {
    const channel = new Channel<ChatStreamEvent>()
    channel.onmessage = onEvent
    return invoke<void>('send_chat_message', { sessionId, content, onEvent: channel })
  },
  /** Agent 模式发消息（#t44）：带工具循环；过程事件与 TurnDone 经 onEvent 推送。
   *  permissionMode：readonly | ask | full（对话框快捷切换；缺省后端回落默认档） */
  sendAgentMessage: (
    sessionId: number,
    content: string,
    permissionMode: 'readonly' | 'ask' | 'full' | null,
    kb: KbAskArgs | null,
    onEvent: (e: ChatStreamEvent) => void,
    attachments?: ChatAttachment[],
  ) => {
    const channel = new Channel<ChatStreamEvent>()
    channel.onmessage = onEvent
    return invoke<void>('send_agent_message', {
      sessionId,
      content,
      permissionMode,
      kb,
      attachments: attachments && attachments.length ? attachments : null,
      onEvent: channel,
    })
  },
  // ---- 对话附件（ADR 0018）----
  uploadChatAttachment: (sessionId: number, path: string) =>
    invoke<ChatAttachment>('upload_chat_attachment', { sessionId, path }),
  uploadChatAttachmentBytes: (sessionId: number, name: string, data: string) =>
    invoke<ChatAttachment>('upload_chat_attachment_bytes', { sessionId, name, data }),
  /** 回答工具审批（Ask 档内联卡片）：answer = once | always | deny（其他值一律按 deny）。
   *  turnId 用于并发回合同 callId 撞车时精确路由 */
  respondAgentApproval: (turnId: string, callId: string, answer: 'once' | 'always' | 'deny') =>
    invoke<void>('respond_agent_approval', { turnId, callId, answer }),
  /** 查询会话仍在等待确认的审批（面板重开/切回会话时还原 awaiting 卡片，0.9.0） */
  listAgentApprovals: (sessionId: number) =>
    invoke<AgentApprovalAsk[]>('list_agent_approvals', { sessionId }),
  /** 用户中断 Agent 回合（已执行的工具不回滚，§4） */
  cancelAgentTurn: (turnId: string) => invoke<void>('cancel_agent_turn', { turnId }),
  /** 笔记 AI 深度整理：无会话、不落库的一次性流式变换；返回值即完整结果（Chunk 经 onEvent 增量推送） */
  aiTransformNote: (content: string, onEvent: (e: ChatStreamEvent) => void) => {
    const channel = new Channel<ChatStreamEvent>()
    channel.onmessage = onEvent
    return invoke<string>('ai_transform_note', { content, onEvent: channel })
  },
  getChatModels: () => invoke<ChatModelConfig[]>('get_chat_models'),
  /** 平台可用模型（「使用平台免费额度」；需登录账号） */
  platformModels: () => invoke<string[]>('platform_models'),
  /** 供应商预设（「添加供应商」快速填充；后台可配，需登录账号。失败时调用方回落内置清单） */
  platformProviderPresets: () => invoke<ProviderPreset[]>('platform_provider_presets'),
  saveChatModels: (models: ChatModelConfig[]) => invoke<ChatModelConfig[]>('save_chat_models', { models }),
  fetchChatProviderModels: (baseUrl: string, apiKey: string, keyId?: string) =>
    invoke<string[]>('fetch_chat_provider_models', { baseUrl, apiKey, keyId }),
  getChatApiKey: (modelId: string) => invoke<string>('get_chat_api_key', { modelId }),
  setChatPanel: (width: number, height: number, open: boolean) =>
    invoke<void>('set_chat_panel', { width, height, open }),
  getChatPanel: () => invoke<[number, number, boolean]>('get_chat_panel'),
  setChatPanelSide: (side: string) => invoke<void>('set_chat_panel_side', { side }),
  /** 全局记住 AI 对话模型选择（后端锁内读改写，主窗/独立窗共用不冲配置） */
  setChatSelectedModel: (name: string) => invoke<void>('set_chat_selected_model', { name }),
  // ---- AI 对话独立窗口（与主窗内嵌抽屉互斥，窗口常驻隐藏、只做 show/hide） ----
  chatWindowGetState: () => invoke<ChatWindowState>('chat_window_get_state'),
  chatWindowToggle: () => invoke<void>('chat_window_toggle'),
  chatWindowClose: () => invoke<void>('chat_window_close'),
  chatWindowSetPinned: (pinned: boolean) =>
    invoke<void>('chat_window_set_pinned', { pinned }),
  chatWindowSaveMode: (enabled: boolean) =>
    invoke<void>('chat_window_save_mode', { enabled }),
  chatWindowOpenSettings: (section?: 'providers' | 'account') =>
    invoke<void>('chat_window_open_settings', { section: section ?? 'providers' }),
  getAppInfo: () => invoke<AppInfo>('get_app_info'),
  createCountdown: (payload: {
    name: string
    repeatMode: string
    endAt: number
    totalMs: number
    intervalMinutes?: number | null
  }) =>
    invoke<Countdown>('create_countdown', {
      name: payload.name,
      repeatMode: payload.repeatMode,
      endAt: payload.endAt,
      totalMs: payload.totalMs,
      intervalMinutes: payload.intervalMinutes ?? null,
    }),
  updateCountdown: (payload: {
    id: number
    name: string
    repeatMode: string
    endAt: number
    totalMs: number
    intervalMinutes?: number | null
  }) =>
    invoke<Countdown>('update_countdown', {
      id: payload.id,
      name: payload.name,
      repeatMode: payload.repeatMode,
      endAt: payload.endAt,
      totalMs: payload.totalMs,
      intervalMinutes: payload.intervalMinutes ?? null,
    }),
  deleteCountdown: (id: number) => invoke<void>('delete_countdown', { id }),
  pauseCountdown: (id: number) => invoke<Countdown>('pause_countdown', { id }),
  resumeCountdown: (id: number) => invoke<Countdown>('resume_countdown', { id }),
  floatCountdown: (id: number) => invoke<Countdown>('float_countdown', { id }),
  unfloatCountdown: (id: number) => invoke<Countdown>('unfloat_countdown', { id }),
  // 同步工作台倒计时卡片可见性：卡片不在已提交布局时后端冻结全部非浮窗倒计时（不计时、不提醒）
  setCountdownCardVisible: (visible: boolean) =>
    invoke<void>('set_countdown_card_visible', { visible }),
  // ---- 剪贴板历史 ----
  /** 列表项只是预览（content 前 200 字、无 html）；全文走 clipboardGet；kind 为空 = 全部类型 */
  clipboardList: (keyword?: string, limit?: number, offset?: number, kind?: ClipboardListKind) =>
    invoke<ClipboardListPage>('clipboard_list', {
      keyword: keyword ?? null,
      limit: limit ?? 50,
      offset: offset ?? 0,
      kind: kind ?? null,
    }),
  /** 单条完整内容（含 html 与全文 content） */
  clipboardGet: (id: number) => invoke<ClipboardItem>('clipboard_get', { id }),
  /** 图片条目的列表缩略图绝对路径（无缓存时后端现生成）；展示用，复制/粘贴/导出仍走原图 */
  clipboardThumb: (id: number) => invoke<string>('clipboard_thumb', { id }),
  clipboardCopy: (id: number) => invoke<void>('clipboard_copy', { id }),
  clipboardPaste: (id: number) => invoke<void>('clipboard_paste', { id }),
  clipboardTogglePin: (id: number) => invoke<ClipboardListItem>('clipboard_toggle_pin', { id }),
  clipboardDelete: (id: number) => invoke<void>('clipboard_delete', { id }),
  clipboardClear: () => invoke<void>('clipboard_clear'),
  clipboardSetPaused: (paused: boolean) => invoke<void>('clipboard_set_paused', { paused }),
  setClipboardMediaEnabled: (image: boolean, file: boolean) =>
    invoke<void>('set_clipboard_media_enabled', { image, file }),
  clipboardExportImage: (id: number, dest: string) =>
    invoke<void>('clipboard_export_image', { id, dest }),
  clipboardActivate: () => invoke<void>('clipboard_activate'),
  clipboardHide: () => invoke<void>('clipboard_hide'),
  setClipboardPasteMethod: (method: string) => invoke<string>('set_clipboard_paste_method', { method }),
  clipboardGetInfo: () => invoke<ClipboardInfo>('clipboard_get_info'),
  setClipboardShortcut: (value: string) => invoke<string>('set_clipboard_shortcut', { value }),
  snoozeUpdate: () => invoke<void>('snooze_update'),
  setClipboardRetention: (maxItems: number, ttlDays: number) =>
    invoke<void>('set_clipboard_retention', { maxItems, ttlDays }),
  // ---- 在线服务 ----
  checkConnectivity: () => invoke<boolean>('check_connectivity'),
  getWeather: () => invoke<WeatherCurrent | null>('get_weather'),
  getQuote: () => invoke<Quote>('get_quote'),
  setWeatherCity: (city: string) => invoke<GeoLocation>('set_weather_city', { city }),
  locateWeatherByIp: () => invoke<GeoLocation>('locate_weather_by_ip'),
  // ---- 扩展系统 ----
  listExtensions: () => invoke<ExtensionEntry[]>('list_extensions'),
  extensionsStamp: () => invoke<number>('extensions_stamp'),
  /** 读取扩展某形态入口 URL（xhub-ext 协议，直接作为 iframe src；入口 HTML 由后端注入桥脚本） */
  readExtensionEntry: (id: string, surface?: string | null) =>
    invoke<string>('read_extension_entry', { id, surface: surface ?? null }),
  /** 在系统文件管理器中打开扩展所在目录（开发调试用；返回实际打开的绝对路径） */
  openExtensionDir: (id: string) => invoke<string>('open_extension_dir', { id }),
  // ---- 「我的扩展」（本机源码目录直挂，登记即加载；见 docs/adr/0005） ----
  getDevModeStatus: () => invoke<DevModeStatus>('get_dev_mode_status'),
  addDevExtension: (path: string) => invoke<DevModeStatus>('add_dev_extension', { path }),
  removeDevExtension: (path: string) => invoke<DevModeStatus>('remove_dev_extension', { path }),
  /** 本机源码目录内容戳（全目录 FNV+mtime；变化即热重载对应 iframe） */
  devExtensionsStamp: () => invoke<number>('dev_extensions_stamp'),
  // ---- 扩展开发技能包（Skills：内置 x-hub-extension 一键装到本机 AI 助手 skills 目录） ----
  getSkillOverview: () => invoke<SkillOverview>('get_skill_overview'),
  /** 安装/更新到指定 skills 根；目标已存在且非本客户端安装时需 `force=true` 覆盖 */
  installSkill: (path: string, force = false) =>
    invoke<SkillOverview>('install_skill', { path, force }),
  uninstallSkill: (path: string) => invoke<SkillOverview>('uninstall_skill', { path }),
  /** 从列表移除自定义目录（只解除登记，不动磁盘文件） */
  removeSkillRoot: (path: string) => invoke<SkillOverview>('remove_skill_root', { path }),
  // ---- 平台账号（登录 / 额度 / 开发者申请；服务端地址是内置常量，不可配置） ----
  accountStatus: () => invoke<AccountStatus>('account_status'),
  accountLoginGithubStart: () => invoke<GithubDeviceStart>('account_login_github_start'),
  accountLoginGithubPoll: (pollId: string) =>
    invoke<GithubPollResult>('account_login_github_poll', { pollId }),
  accountLoginEmailSend: (email: string) =>
    invoke<EmailSendResult>('account_login_email_send', { email }),
  accountLoginEmailVerify: (email: string, code: string) =>
    invoke<AccountStatus>('account_login_email_verify', { email, code }),
  accountLogout: () => invoke<AccountStatus>('account_logout'),
  /** 兑换邀请码：账号与权益解耦，兑换后才发额度、才可申请开发者 */
  accountRedeem: (code: string) => invoke<AccountStatus>('account_redeem', { code }),
  devApply: (reason: string) => invoke<DevApplyStatus>('dev_apply', { reason }),
  devApplyStatus: () => invoke<DevApplyStatus>('dev_apply_status'),
  /** 我的在线设备（不含 token 明文） */
  accountListDevices: () =>
    invoke<{ devices: AccountDevice[]; max: number }>('account_list_devices'),
  /** 撤销某台设备（换机/设备丢失时用） */
  accountRevokeDevice: (id: number) => invoke<unknown>('account_revoke_device', { id }),
  // ---- 扩展发布（打包上传 / 我的提交 / 撤回） ----
  /** newVersion 非空时，Rust 端会先把它写回扩展 manifest.json（须大于当前版本）再打包上传；
   *  author 非空且与 manifest 当前署名不同时同样先回写 `author` 字段（市场卡片与详情页展示用它） */
  devSubmit: (
    id: string,
    changelog?: string,
    minAppVersion?: string,
    homepage?: string,
    screenshots?: string[],
    newVersion?: string,
    author?: string,
    category?: string,
  ) =>
    invoke<SubmitResult>('dev_submit', {
      id,
      changelog: changelog ?? null,
      minAppVersion: minAppVersion ?? null,
      homepage: homepage ?? null,
      screenshots: screenshots && screenshots.length ? screenshots : null,
      newVersion: newVersion ?? null,
      author: author ?? null,
      category: category ?? null,
    }),
  /** 安装上报（前端装成后调用）：返回服务端是否新建了计数（true = 本次安装被计数，可就地 +1）；失败返回 false 不报错 */
  reportMarketInstall: (id: string) => invoke<boolean>('report_market_install', { extId: id }),
  /** 读本地图片为 data URL（发布弹窗的截图缩略图预览用；作者选的图不在资产白名单目录里） */
  readImageDataUrl: (path: string) => invoke<string>('read_image_data_url', { path }),
  /**
   * 「引用上一版截图」：下载市场清单里该扩展已上架版本的截图 URL 到本地临时文件。
   * 返回成功下载的本地路径列表（失效/非图片的 URL 会被跳过；全部失败时 reject）。
   */
  fetchRemoteScreenshots: (urls: string[]) => invoke<string[]>('fetch_remote_screenshots', { urls }),
  devListSubmissions: (page?: number, pageSize?: number) =>
    invoke<DevSubmissionList>('dev_list_submissions', {
      page: page ?? null,
      pageSize: pageSize ?? null,
    }),
  devGetSubmission: (id: number) =>
    invoke<{ submission: DevSubmissionDetail }>('dev_get_submission', { id }),
  devWithdrawSubmission: (id: number) => invoke<unknown>('dev_withdraw_submission', { id }),
  /** 发布前本地预检（作者侧 lint：manifest / 权限申报 / 桥 API 可用性） */
  precheckExtension: (id: string) => invoke<PrecheckResult>('precheck_extension', { id }),
  /** 打开扩展的独立窗口（window 形态） */
  openExtensionWindow: (id: string) => invoke<void>('open_extension_window', { id }),
  /** 卸载扩展（停止 service 后端进程并删除目录） */
  uninstallExtension: (id: string) => invoke<void>('uninstall_extension', { id }),
  /** 从本地压缩包（.xhpack，zip 格式）安装扩展，返回扩展 id */
  installLocalArchive: (path: string) => invoke<string>('install_local_archive', { path }),
  /** 查询扩展权限状态（manifest 声明 → 是否授予） */
  getExtensionPermissions: (id: string) =>
    invoke<Record<string, boolean>>('get_extension_permissions', { id }),
  /** 设置扩展某权限开关 */
  setExtensionPermission: (id: string, permission: string, granted: boolean) =>
    invoke<void>('set_extension_permission', { id, permission, granted }),
  // ---- 扩展快捷键（ext_shortcut.rs；方案 docs/extension-shortcut-plan.md） ----
  /** 全部扩展的快捷键裁定结果（设置页「扩展快捷键」分组；含未生效的，state/reason 给原因） */
  listExtensionShortcuts: () => invoke<ExtensionShortcutGroup[]>('list_extension_shortcuts'),
  /** 改某扩展某动作的键（null = 恢复 manifest 默认）；冲突 / 非法时 reject 且不保存 */
  setExtensionShortcutKey: (id: string, actionId: string, key: string | null) =>
    invoke<ExtensionShortcutInfo>('set_extension_shortcut_key', { id, actionId, key }),
  /** 单个动作开关：关 = 不注册但保留键值 */
  setExtensionShortcutEnabled: (id: string, actionId: string, enabled: boolean) =>
    invoke<ExtensionShortcutInfo>('set_extension_shortcut_enabled', { id, actionId, enabled }),
  /** 重新裁定并同步扩展热键（扩展集可能变了：装 / 卸 / 更新 / dev 目录增删） */
  syncExtensionShortcuts: () => invoke<number>('sync_extension_shortcuts'),
  /** background 动作命中但扩展没有活着的页面：右下角通知（主窗可能隐藏，toast 看不见） */
  extensionShortcutNotRunning: (extName: string, actionTitle: string) =>
    invoke<void>('extension_shortcut_not_running', { extName, actionTitle }),
  /** 扩展独立窗挂载后取走首次建窗前暂存的快捷键动作（避免首按丢事件） */
  takePendingExtShortcut: (extId: string) =>
    invoke<ExtShortcutFired[]>('take_pending_ext_shortcut', { extId }),
  // ---- 扩展市场 ----
  getMarketRegistry: () => invoke<MarketStatus>('get_market_registry'),
  /** 拉取远端市场清单（fetch 原始字节 + Ed25519 验签 + 原子落缓存），失败回退本地缓存 */
  refreshMarketRegistry: () => invoke<MarketStatus>('refresh_market_registry'),
  /** 把扩展目录打成 .xhpack（manifest 在包根，排除 node_modules 与隐藏项） */
  packExtensionArchive: (id: string, outPath?: string | null) =>
    invoke<PackedArchive>('pack_extension_archive', { id, outPath: outPath ?? null }),
  /** 从市场下载并安装扩展（流式下载 + sha256 校验 + 解包），返回扩展 id */
  installFromMarket: (extension: MarketExtension) =>
    invoke<string>('install_from_market', { extension }),
  /** 从市场更新扩展（校验 + 版本比较 + 备份 + 保留用户点文件 + 原子替换 + 回滚），返回扩展 id */
  updateFromMarket: (extension: MarketExtension) =>
    invoke<string>('update_extension', { extension }),
  // ---- 扩展反馈（平台托管、公开可见） ----
  /** 提交扩展反馈（匿名可；登录时服务端记用户名）。返回反馈 id */
  submitExtensionFeedback: (payload: {
    extId: string
    kind: ExtensionFeedbackKind
    body: string
    contact?: string
    diagnostics?: string
    appVersion?: string
    extVersion?: string
  }) =>
    invoke<number>('submit_extension_feedback', {
      extId: payload.extId,
      kind: payload.kind,
      body: payload.body,
      contact: payload.contact ?? null,
      diagnostics: payload.diagnostics ?? null,
      appVersion: payload.appVersion ?? null,
      extVersion: payload.extVersion ?? null,
    }),
  /** 某扩展的公开反馈列表（匿名可读；不含联系方式与诊断） */
  listExtensionFeedback: (extId: string) =>
    invoke<ExtensionFeedbackPage>('list_extension_feedback', { extId }),
  /** 我发布的扩展与未读数（未登录返回全 0，不报错） */
  feedbackInboxUnread: () => invoke<FeedbackUnread>('feedback_inbox_unread'),
  /** 开发者收件箱完整列表（需登录且为扩展所有者；含联系方式与诊断） */
  feedbackInboxList: (extId: string) =>
    invoke<ExtensionFeedback[]>('feedback_inbox_list', { extId }),
  /** 把这批反馈标记为已读（服务端水位推到当前最大 id） */
  feedbackMarkRead: (extId: string) => invoke<void>('feedback_mark_read', { extId }),
  /** 公开回复（可同时标记为已解决） */
  feedbackReply: (id: number, reply: string, resolved = false) =>
    invoke<void>('feedback_reply', { id, reply, resolved }),
  /** 隐藏 / 恢复一条反馈（软删：公开面消失，管理员仍可见） */
  feedbackHide: (id: number, hidden = true) => invoke<void>('feedback_hide', { id, hidden }),
  // ---- 应用更新 ----
  /** 检查应用更新（拉取 update.json + Ed25519 验签 + 版本比较），失败静默返回无更新。
   * `manual`：About 页手动触发时传 true——忽略「跳过此版本」记录，让用户能再次主动获取该版本。 */
  checkForUpdate: (manual = false) => invoke<UpdateInfo>('check_for_update', { manual }),
  /** 下载可用更新（重新验签清单 + 流式下载 + sha256 校验 + 写待应用标记后广播 update-ready） */
  downloadUpdate: (version: string) => invoke<UpdateInfo>('download_update', { version }),
  /** 读取当前更新状态（本地标记，不发网络请求） */
  getUpdateStatus: () => invoke<UpdateInfo>('get_update_status'),
  /** 记录「跳过此版本」：该版本后续不再提示更新 */
  skipUpdateVersion: (version: string) => invoke<void>('skip_update_version', { version }),
  /** 打开外部链接（系统默认浏览器；仅放行 http/https） */
  openExternal: (url: string) => invoke<void>('open_external', { url }),
  /** 桥 API 统一分发：扩展 iframe 经主窗口转发调用 */
  xhubCall: (extId: string, namespace: string, method: string, args: unknown) =>
    invoke<unknown>('xhub_call', { extId, namespace, method, args }),
  // ---- 知识库（docs/knowledge-base-builtin-plan.md）----
  kbOverview: () => invoke<KbOverview>('kb_overview'),
  kbCollectionsList: () => invoke<KbCollection[]>('kb_collections_list'),
  kbCollectionCreate: (name: string, color = '') =>
    invoke<KbCollection>('kb_collection_create', { name, color }),
  kbCollectionUpdate: (id: number, name: string, color?: string) =>
    invoke<KbCollection>('kb_collection_update', { id, name, color: color ?? null }),
  kbCollectionDelete: (id: number) => invoke<void>('kb_collection_delete', { id }),
  kbDocumentsList: (opts: {
    collectionId?: number | null
    filter?: 'favorite' | 'recent' | 'uncategorized' | null
    kind?: string | null
    status?: string | null
    query?: string | null
    limit?: number
    offset?: number
  } = {}) =>
    invoke<KbDocument[]>('kb_documents_list', {
      collectionId: opts.collectionId ?? null,
      filter: opts.filter ?? null,
      kind: opts.kind ?? null,
      status: opts.status ?? null,
      query: opts.query ?? null,
      limit: opts.limit ?? null,
      offset: opts.offset ?? null,
    }),
  kbDocumentDetail: (id: number) => invoke<KbDocumentDetail>('kb_document_detail', { id }),
  kbSetFavorite: (id: number, on: boolean) =>
    invoke<boolean>('kb_set_favorite', { id, on }),
  kbAddFiles: (paths: string[], collectionId?: number | null) =>
    invoke<KbAddResult>('kb_add_files', { paths, collectionId: collectionId ?? null }),
  kbAddUrl: (url: string, collectionId?: number | null) =>
    invoke<KbAddResult>('kb_add_url', { url, collectionId: collectionId ?? null }),
  kbAddNotes: (noteIds: number[], collectionId?: number | null) =>
    invoke<KbAddResult>('kb_add_notes', { noteIds, collectionId: collectionId ?? null }),
  kbImportableNotes: () => invoke<KbImportableNote[]>('kb_importable_notes'),
  kbRetryDocument: (id: number) => invoke<void>('kb_retry_document', { id }),
  kbReindexDocument: (id: number) => invoke<void>('kb_reindex_document', { id }),
  kbDeleteDocument: (id: number) => invoke<void>('kb_delete_document', { id }),
  /** 批量移出知识库（同样级联删分块 / 向量 / FTS 索引） */
  kbDeleteDocuments: (ids: number[]) => invoke<number>('kb_delete_documents', { ids }),
  /** 批量移动资料到集合（collectionId = null → 未归类） */
  kbMoveDocuments: (ids: number[], collectionId: number | null) =>
    invoke<number>('kb_move_documents', { ids, collectionId }),
  /** 在系统文件管理器中显示这份资料的原文件副本（kb/files 下） */
  kbRevealDocument: (id: number) => invoke<void>('kb_reveal_document', { id }),
  kbResolveChunks: (ids: number[]) => invoke<KbResolvedChunk[]>('kb_resolve_chunks', { ids }),
  embeddingSettingsGet: () => invoke<EmbeddingSettingsView>('embedding_settings_get'),
  embeddingTest: (cfg: EmbeddingInput) =>
    invoke<EmbeddingTestResult>('embedding_test', { cfg }),
  embeddingSettingsSave: (input: EmbeddingInput) =>
    invoke<EmbeddingSettingsView>('embedding_settings_save', { input }),
  embeddingSettingsClear: () => invoke<EmbeddingSettingsView>('embedding_settings_clear'),
  /** 选择向量模型（来自供应商已配置的模型条目；自动复制该条目的 Key 到 embedding 钥匙串） */
  kbSetEmbeddingModel: (modelId: string) =>
    invoke<EmbeddingSettingsView>('kb_set_embedding_model', { modelId }),
  /** 选择重排模型（来自供应商已配置的模型条目；自动复制该条目的 Key） */
  kbSetRerankModel: (modelId: string) =>
    invoke<RerankSettingsView>('kb_set_rerank_model', { modelId }),
  kbVectorStatus: () => invoke<KbVectorStatus>('kb_vector_status'),
  kbRevectorizeAll: () => invoke<number>('kb_revectorize_all'),
  rerankSettingsGet: () => invoke<RerankSettingsView>('rerank_settings_get'),
  rerankTest: (cfg: RerankInput) => invoke<RerankTestResult>('rerank_test', { cfg }),
  rerankSettingsSave: (input: RerankInput) =>
    invoke<RerankSettingsView>('rerank_settings_save', { input }),
  rerankSettingsClear: () => invoke<RerankSettingsView>('rerank_settings_clear'),
  kbEnhancementStatus: () => invoke<KbEnhancementStatus>('kb_enhancement_status'),
  kbEnhancementSettingsSave: (input: {
    contextEnabled: boolean
    contextModel: string
    parentChildEnabled: boolean
  }) => invoke<KbEnhancementStatus>('kb_enhancement_settings_save', input),
  kbContextGenerateAll: () => invoke<number>('kb_context_generate_all'),
  kbReindexAll: () => invoke<number>('kb_reindex_all'),
  kbDebugSearch: (input: {
    query: string
    queries?: string[] | null
    scope?: KbScope | null
    limit?: number
  }) => invoke<KbSearchOutcome>('kb_debug_search', {
    query: input.query,
    queries: input.queries ?? null,
    scope: input.scope ?? null,
    limit: input.limit ?? null,
  }),
  // ---- 云同步（docs/sync-protocol.md §8.3 的 9 条命令）----
  /** 同步总状态（SyncPanel 首屏） */
  syncStatus: () => invoke<SyncStatus>('sync_status'),
  /** 云端空间统计（同步空间四格 + 大小）；未配对/离线时抛错 */
  syncCloudStats: () => invoke<SyncCloudStats>('sync_cloud_stats'),
  /** 开启云同步：设口令 → 派生 → 建空间；口令至少 8 位，失败抛中文错误 */
  syncEnable: (passphrase: string) =>
    invoke<{ spaceId: string; deviceId: string }>('sync_enable', { passphrase }),
  /** 出配对二维码：返回二维码内容 JSON 字符串（只含一次性配对凭据，无任何密钥） */
  syncBeginPairing: () => invoke<string>('sync_begin_pairing'),
  /** 轮询配对状态（弹窗打开期间 2s 一次） */
  syncPollPairing: (pairingId: string) =>
    invoke<SyncPairingPoll>('sync_poll_pairing', { pairingId }),
  /** 自动同步（聚焦/定时/配对完成后由后端自触发；受「自动同步」开关门控，前端一般不用手动调） */
  syncAuto: () => invoke<SyncNowResult & { skipped?: boolean; reason?: string }>('sync_auto'),
  /** 云同步「自动同步」开关：开 = 后台触发点自动同步；关 = 只手动「立即同步」 */
  setSyncAutoEnabled: (enabled: boolean) => invoke<boolean>('set_sync_auto_enabled', { enabled }),
  /** 取消配对会话（关闭二维码 / 过期时） */
  syncPairingCancel: (pairingId: string) => invoke<void>('sync_pairing_cancel', { pairingId }),
  /** 一次完整同步轮（pull → push）；应用过远端数据则后端广播 sync-applied */
  syncNow: () => invoke<SyncNowResult>('sync_now'),
  /** 更换同步口令：全量解密 → 新钥匙重加密（记录 + 图片资产）→ repush → 换服务端 salt。
   *  失败时后端保证空间未被改动（不会留下新旧钥匙混存的状态）。 */
  syncChangePassphrase: (newPassphrase: string) =>
    invoke<{ keyVersion: number; reencrypted: number; total: number; assetsReencrypted: number }>(
      'sync_change_passphrase',
      { newPassphrase },
    ),
  /** 用本机数据重建云端：删旧空间 → 建新空间（新盐）→ 本地重置 → 首推全量。
   *  ⚠️ 不可逆：旧空间密文与图片全删、其它设备需重新扫码、它们未同步到本机的改动会丢失。
   *  调用前必须让用户二次确认并输入重建后的口令（≥8 位，两遍）。marked = 本次标脏待推的本机行数。 */
  syncRebuildFromLocal: (passphrase: string) =>
    invoke<{ spaceId: string; marked: number; sync: SyncNowResult }>('sync_rebuild_from_local', {
      passphrase,
    }),
  /** 设备列表（本空间的活跃设备）；limits = 生效的绑定上限（后台可按账号调整，旧服务端无此字段） */
  syncDeviceList: () => invoke<{ devices: SyncDeviceInfo[]; limits?: { desktop: number; mini: number } }>('sync_device_list'),
  /** 撤销某台设备（主人操作，撤销后该设备需重新扫码） */
  syncRevokeDevice: (deviceId: string) => invoke<unknown>('sync_revoke_device', { deviceId }),
  /** 关闭本机同步：吊销自己的设备行 + 清本地钥匙（云端密文保留） */
  syncDisable: () => invoke<{ ok: boolean }>('sync_disable'),
  // ---- 启动密码 / 主窗锁屏 ----
  /** 锁屏状态（是否设了密码 + 两个触发开关） */
  appLockStatus: () => invoke<AppLockStatus>('app_lock_status'),
  /** 首次设置启动密码；返回只显示一次的恢复码。recoveryCode 为空时随机生成，填了则手动设置 */
  appLockSetPassword: (
    newPassword: string,
    onStartup: boolean,
    onRestore: boolean,
    recoveryCode?: string | null,
  ) =>
    invoke<AppLockSetupResult>('app_lock_set_password', {
      newPassword,
      onStartup,
      onRestore,
      recoveryCode: recoveryCode || null,
    }),
  /** 修改密码（验证当前密码）；恢复码重新生成（可用 recoveryCode 手动指定） */
  appLockChangePassword: (
    currentPassword: string,
    newPassword: string,
    recoveryCode?: string | null,
  ) =>
    invoke<AppLockSetupResult>('app_lock_change_password', {
      currentPassword,
      newPassword,
      recoveryCode: recoveryCode || null,
    }),
  /** 校验解锁密码：true = 正确，false = 密码不对，异常 = 未设置/数据损坏 */
  appLockVerify: (password: string) => invoke<boolean>('app_lock_verify', { password }),
  /** 忘记密码：用恢复码重置密码；成功后生成新的恢复码 */
  appLockResetWithRecovery: (recoveryCode: string, newPassword: string) =>
    invoke<AppLockSetupResult>('app_lock_reset_with_recovery', { recoveryCode, newPassword }),
  /** 重新生成恢复码（需要当前密码）；recoveryCode 填了则按手动设置的来 */
  appLockNewRecovery: (currentPassword: string, recoveryCode?: string | null) =>
    invoke<AppLockSetupResult>('app_lock_new_recovery', {
      currentPassword,
      recoveryCode: recoveryCode || null,
    }),
  /** 一键复制恢复码到剪贴板（走应用自己的剪贴板写入，不进剪贴板历史） */
  appLockCopyRecovery: (code: string) => invoke<void>('app_lock_copy_recovery', { code }),
  /** 改两个触发开关（启动时 / 从托盘·最小化恢复时） */
  appLockSetOptions: (onStartup: boolean, onRestore: boolean) =>
    invoke<AppLockStatus>('app_lock_set_options', { onStartup, onRestore }),
  /** 关闭启动密码（验证当前密码后删除锁屏配置） */
  appLockDisable: (currentPassword: string) =>
    invoke<AppLockStatus>('app_lock_disable', { currentPassword }),
  /** macOS 隐私权限状态（辅助功能 = 剪贴板自动粘贴；屏幕录制 = 截图/GIF 录屏）。
   *  两张权限都只能由用户在系统设置里授予，应用侧只能查询 + 跳转。非 macOS 恒为已授权。 */
  macosPermissionStatus: () =>
    invoke<{ accessibility: boolean; screen_recording: boolean }>('macos_permission_status'),
  /** 打开系统设置的隐私面板（Privacy_Accessibility / Privacy_ScreenCapture） */
  macosOpenPrivacyPane: (pane: string) => invoke<void>('macos_open_privacy_pane', { pane }),
}
