use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use crate::models::ChatModelConfig;

/// 全局配置写锁：串行化所有「读-改-写」配置命令。
/// 防止并发下旧快照互相覆盖——典型事故：`save_chat_models` 刚把新模型写入 app.json，
/// 另一个命令用启动时读到的旧 `chat_models`（空/过期）整体覆写，导致配置的供应商「消失」。
static CONFIG_LOCK: Mutex<()> = Mutex::new(());

/// 获取配置写锁（所有读-改-写配置的调用点都必须持有它）
pub fn lock() -> MutexGuard<'static, ()> {
    CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WindowState {
    pub width: f64,
    pub height: f64,
    pub x: Option<f64>,
    pub y: Option<f64>,
    pub always_on_top: bool,
}

impl Default for WindowState {
    fn default() -> Self {
        Self {
            width: 1400.0,
            height: 900.0,
            x: None,
            y: None,
            always_on_top: false,
        }
    }
}

/// 工作台「自定义速达」槽位的内容配置（槽位 id 固定为 suda1..suda4，同便签 1/2 的池子模式）。
/// 纯前端读写（用户可编辑项，经 save_config 整体落盘），后端不解释字段含义。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SudaCustomModuleConfig {
    /// 槽位 id：suda1 / suda2 / suda3 / suda4
    #[serde(default)]
    pub id: String,
    /// 内容来源：pinned(手动挑选,顺序=resource_ids) / app / web / file(整个大类) / subcategory(指定小类) / zone(指定分区)
    #[serde(default)]
    pub source: String,
    /// source = subcategory 时的小类名（resources.category 口径）
    #[serde(default)]
    pub subcategory: String,
    /// source = zone 时的分区 id（resources.zone_id 口径；null = 未指定，成员增删实时过滤、自动跟随）
    #[serde(default)]
    pub zone_id: Option<i64>,
    /// source = pinned 时的资源 id 序（勾选顺序即展示顺序；已删除的资源自动跳过）
    #[serde(default)]
    pub resource_ids: Vec<i64>,
}

/// 工作台自定义布局方案（最多保存 3 个；layout 为 placements JSON 数组字符串）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct DashboardLayoutPreset {
    pub name: String,
    pub layout: String,
}

impl Default for DashboardLayoutPreset {
    fn default() -> Self {
        Self {
            name: String::new(),
            layout: String::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    /// 主题模式：light / dark / system（旧配置中的 `theme` 字段自动映射到此字段）
    #[serde(alias = "theme")]
    pub theme_mode: String,
    /// 主题预设：indigo / green / morandi / midnight
    pub theme_preset: String,
    /// 强调色（hex，如 #5B5BF5）；null 表示跟随预设推荐强调色
    pub accent_color: Option<String>,
    /// 应用壁纸：主窗口背景图片的绝对路径（空 = 未设置，回退主题渐变背景）
    #[serde(default)]
    pub wallpaper_path: String,
    /// 壁纸整屏静态模糊（ADR 0002：模糊作用于壁纸层整体，非卡片局部 backdrop）
    #[serde(default = "default_true")]
    pub wallpaper_blur: bool,
    /// 壁纸蒙版：主题底色罩层不透明度（0–0.85，默认 0.3），在壁纸鲜亮度与文字对比度间取平衡
    #[serde(default = "default_wallpaper_veil")]
    pub wallpaper_veil: f64,
    /// 沉浸模式：卡片改用真毛玻璃 backdrop-filter 局部取景模糊（ADR 0003 受控例外，默认关）
    #[serde(default)]
    pub wallpaper_immersive: bool,
    /// 卡片玻璃透明度（0.4–1.0，1.0 = 默认不透明观感）
    #[serde(default = "one")]
    pub glass_opacity: f64,
    /// 工作台外框圆角（默认开启）：主窗口四角与卡片一致的 12px 圆角；
    /// 关闭 = 直角（窗口本身不透明化）。前端写 saveConfig，Rust 只存不解释
    #[serde(default = "default_true")]
    pub workbench_rounded: bool,
    /// 侧边栏展开/收缩功能开关（默认关闭）
    pub sidebar_toggle: bool,
    /// 侧边栏展开态宽度（px，200–360，默认 220）。
    /// 只影响展开态；收起态恒为 56px。前端写 saveConfig，Rust 只存不解释
    #[serde(default = "default_sidebar_width")]
    pub sidebar_width: f64,
    pub window: WindowState,
    pub global_shortcut: String,
    /// 主页面「中上区块」显示内容：
    /// countdown(默认倒计时) / token(Token 统计) / notes(速记统计) / todo(待办概览) / resources(速达数量)
    pub dashboard_mid_content: String,
    /// 工作台自定义布局（placements JSON 数组字符串；空串 = 未自定义，回退推荐布局）
    #[serde(default)]
    pub dashboard_layout: String,
    /// 用户保存的默认布局快照（placements JSON 数组字符串；空串 = 未保存过，恢复默认不可用）。
    /// 独立于生效布局：编辑器里改布局不影响快照，恢复默认永远回到保存那一刻的样子
    #[serde(default)]
    pub dashboard_default_layout: String,
    /// 用户保存的自定义布局方案（最多 3 个；不含当前生效布局）
    #[serde(default)]
    pub dashboard_layout_presets: Vec<DashboardLayoutPreset>,
    /// 倒计时到点提示音（默认关闭）
    pub countdown_sound: bool,
    /// 时钟卡片语录（工作台时间卡片下方显示的一句话，空串时回退默认）
    pub clock_quote: String,
    /// 右下角通知弹窗的驻留时长（毫秒，1000–60000；到点自动淡出）。
    /// 后端每次推送通知时读当前值随事件下发，改设置立即生效（无需重启通知窗）
    #[serde(default = "default_notice_duration_ms")]
    pub notice_duration_ms: i64,
    /// 联网功能总开关（默认开启）：有网显示在线内容、无网自动隐藏；关闭后完全不发起网络请求
    #[serde(default = "default_true")]
    pub online_enabled: bool,
    /// 云同步「自动同步」开关（默认关闭）：开启后 outbox 非空 / 定时对账 / 聚焦返回
    /// 自动跑一轮同步（内部 20s 节流）；关闭则只在用户点「立即同步」时同步
    #[serde(default)]
    pub sync_auto_enabled: bool,
    /// Agent 权限三档（#t47）：readonly / ask / full；对话框可临时切换，这里是持久默认档
    #[serde(default = "default_agent_permission_mode")]
    pub agent_permission_mode: String,
    /// 「AI 助手 → 关于我」：用户自填档案，agent system prompt 只读注入（空 = 整段省略，计划 §4）
    #[serde(default)]
    pub agent_about_me: String,
    /// 完全权限档下危险操作仍逐次提示（子开关，默认关；2026-10-13 拍板：完全权限=风险自担）
    #[serde(default)]
    pub agent_prompt_on_dangerous: bool,
    /// AI 助手调用扩展工具的总开关（默认开）：关闭后 extension_tool_list/call 一律返回空/拒绝，
    /// 扩展在 manifest.agent.tools 声明的工具不再进入聚合清单
    #[serde(default = "default_true")]
    pub agent_ext_tools_enabled: bool,
    /// 每扩展授权（缺项 = 允许）：扩展设置弹窗「允许 AI 助手调用」写入；
    /// 键为扩展 id，false = 该扩展声明的 AI 工具整体退出聚合清单（运行时审批三档照常兜底）
    #[serde(default)]
    pub agent_ext_tool_grants: std::collections::HashMap<String, bool>,
    /// 长会话自动压缩（2026-12-30）：发消息前估算模型上下文的字符数，超过阈值就把
    /// 「最近 `agent_compact_keep_turns` 轮之外」的完整 turn 交给当前模型摘要化（Claude Code
    /// auto-compact / Codex 同款）。默认 80,000 字符：中文约 1 字≈1 token，给 128k 窗口留足
    /// system prompt、34 个工具定义与本轮工具结果膨胀的余量；小窗口模型按比例调低，0 = 关闭
    #[serde(default = "default_agent_compact_threshold_chars")]
    pub agent_compact_threshold_chars: u32,
    /// 压缩时原样保留的最近完整 turn 数（默认 3，下限 1）：近期对话与工具过程对当前任务最关键，
    /// 本轮 user 消息所在的 turn 永远不进摘要
    #[serde(default = "default_agent_compact_keep_turns")]
    pub agent_compact_keep_turns: u32,
    /// 单回合限制总开关（默认关闭，对齐 DSH 的 agent loop：loop 本身没有内置回合预算，
    /// 上下文交给自动压缩、长任务由用户随时点停止）。关闭时下面的超时 / token 预算与
    /// 轮数上限（`turn::MAX_ROUNDS`）都不生效；开启后任一触顶进入「末轮不下发工具强制收尾」
    #[serde(default)]
    pub agent_turn_budget_enabled: bool,
    /// 回合预算（ADR 0018）：回合总超时秒数（默认 600，0 = 不限）与累计 token 预算
    /// （默认 500,000，0 = 不限）；仅在 `agent_turn_budget_enabled` 开启时生效
    #[serde(default = "default_agent_turn_timeout_secs")]
    pub agent_turn_timeout_secs: u64,
    #[serde(default = "default_agent_turn_token_budget")]
    pub agent_turn_token_budget: i64,
    /// 隐藏窗口降低内存占用（默认开启）：窗口隐藏时把 WebView2 内存目标级别设为
    /// Low（弃缓存换页、脚本照常运行），显示前恢复 Normal。见 webview_mem.rs
    #[serde(default = "default_true")]
    pub webview_mem_low_on_hide: bool,
    /// 天气城市展示名（空串 = 未配置，天气卡不显示）
    #[serde(default)]
    pub weather_city: String,
    /// 天气经纬度缓存（geocoding / IP 定位后写入；0 表示未配置）
    #[serde(default)]
    pub weather_lat: f64,
    #[serde(default)]
    pub weather_lng: f64,
    /// 名言来源：online（在线 hitokoto，离线回退本地语料）/ local（仅本地语料）
    #[serde(default = "default_quote_source")]
    pub quote_source: String,
    /// AI 对话自定义模型配置（不绑定厂商，统一 OpenAI 兼容协议；api_key 不落盘）
    pub chat_models: Vec<ChatModelConfig>,

    // ---- 知识库检索增强（docs/knowledge-base-builtin-plan.md §5.2 / §9）----
    // 均由后端 `kb_*` / `embedding_*` / `rerank_*` 命令独占写盘；必须同时登记到
    // `merge_disk_authoritative` 与 `BACKEND_MANAGED_FIELDS`，否则 save_config 的
    // 启动快照会把这些设置回滚。Key 一律不在配置里，由钥匙串单独保存。
    /// Embedding 服务显示名（仅提示用）
    #[serde(default)]
    pub embedding_provider_name: String,
    /// OpenAI 兼容根地址（请求 `{base_url}/embeddings`）
    #[serde(default)]
    pub embedding_base_url: String,
    /// Embedding 模型名；为空视为未配置 → 关键词模式
    #[serde(default)]
    pub embedding_model: String,
    /// 测试连通时从返回向量长度写入；用于校验与 model_key
    #[serde(default)]
    pub embedding_dim: Option<u32>,
    /// Rerank 服务显示名
    #[serde(default)]
    pub rerank_provider_name: String,
    /// Rerank 服务根地址（请求 `{base_url}/rerank`）
    #[serde(default)]
    pub rerank_base_url: String,
    /// Rerank 模型名；为空表示未配置 → 跳过重排
    #[serde(default)]
    pub rerank_model: String,
    /// Contextual Retrieval 上下文前缀开关（默认关；改动后已有资料需重新索引）
    #[serde(default)]
    pub knowledge_context_enabled: bool,
    /// 生成上下文前缀用的聊天模型 id / 名称；空 = 用默认聊天模型
    #[serde(default)]
    pub knowledge_context_model: String,
    /// 父子分块开关（默认关；改动后已有资料需重新索引）
    #[serde(default)]
    pub knowledge_parent_child_enabled: bool,

    /// AI 对话右侧面板宽度（320–640px，持久化用户拖拽结果）
    pub chat_panel_width: f64,
    /// AI 对话右侧面板是否展开
    pub chat_panel_open: bool,
    /// AI 对话面板方位：left / right / top / bottom（默认右侧）
    #[serde(default = "default_chat_panel_side")]
    pub chat_panel_side: String,
    /// AI 对话面板在「顶部/底部」方位时的高度（320–640px 之外的拖拽会钳制）
    #[serde(default = "default_chat_panel_height")]
    pub chat_panel_height: f64,
    /// AI 对话右侧面板透明度（0.5–1.0，可在设置中调整）
    #[serde(default = "default_chat_panel_opacity")]
    pub chat_panel_opacity: f64,
    /// AI 对话是否以独立窗口打开（true = 独立小窗，false = 主窗内嵌抽屉，默认）
    #[serde(default)]
    pub chat_window_mode: bool,
    /// 全局记住的 AI 对话模型选择（无会话态/新建会话使用；空串 = 未设置，回落默认模型）。
    /// 值与会话 model_name 同口径：平台入口名或**模型条目 id**（同名模型靠 id 区分，见
    /// commands::pick_chat_model）；会话内切模型同时写会话 model_name，打开旧会话仍跟随会话自己的模型
    #[serde(default)]
    pub chat_selected_model: String,
    /// AI 对话独立窗口宽度（逻辑 px，由窗口缩放拖拽记忆）
    #[serde(default = "default_chat_window_width")]
    pub chat_window_width: f64,
    /// AI 对话独立窗口高度（逻辑 px）
    #[serde(default = "default_chat_window_height")]
    pub chat_window_height: f64,
    /// AI 对话独立窗口位置（物理 px，拖动松手后由后端记忆，与悬浮球/倒计时浮窗同约定）
    #[serde(default)]
    pub chat_window_x: Option<f64>,
    #[serde(default)]
    pub chat_window_y: Option<f64>,
    /// AI 对话独立窗口是否置顶（自制标题栏的图钉按钮切换）
    #[serde(default)]
    pub chat_window_pinned: bool,
    /// 剪贴板历史全局呼出快捷键（默认 Ctrl+Alt+V，可配置）
    pub clipboard_shortcut: String,
    /// 全局搜索呼出快捷键（默认 Ctrl+K，可配置，全局注册）
    #[serde(default = "default_search_shortcut")]
    pub search_shortcut: String,
    /// AI 对话呼出快捷键（默认 Ctrl+Shift+K，可配置，全局注册）
    #[serde(default = "default_chat_shortcut")]
    pub chat_shortcut: String,
    /// 速记呼出快捷键（默认 Ctrl+Shift+N，可配置，全局注册；唤起主窗→切速记→聚焦新建）
    #[serde(default = "default_notes_shortcut")]
    pub notes_shortcut: String,
    /// 截图呼出快捷键（默认 Ctrl+Shift+A，可配置，全局注册；唤起选区层，框选松手直接出图）
    #[serde(default = "default_shot_shortcut")]
    pub shot_shortcut: String,
    /// 历史兼容字段：GIF 录制入口已并入截图调整态工具栏（issue #51），不再单独注册热键；
    /// 保留字段只让旧版 app.json 反序列化不丢数据。
    #[serde(default = "default_recorder_shortcut")]
    pub recorder_shortcut: String,
    /// GIF 保存目录（设置 → 功能可选；空 = 默认 数据根\captures，失效时自动回退默认）
    #[serde(default)]
    pub recorder_save_dir: String,
    /// GIF 录制默认帧率（1–60，默认 20；选区层不再逐次选择，统一用此默认值）
    #[serde(default = "default_recorder_fps")]
    pub recorder_fps: u32,
    /// 各全局快捷键是否启用（默认开）。关掉 = 注销该热键且不再注册，但**保留已录的键值**，
    /// 重新打开即恢复——比「清空键值」更明确，也不会因录错删空而悄悄失效。
    #[serde(default = "default_true")]
    pub global_shortcut_enabled: bool,
    #[serde(default = "default_true")]
    pub clipboard_shortcut_enabled: bool,
    #[serde(default = "default_true")]
    pub search_shortcut_enabled: bool,
    #[serde(default = "default_true")]
    pub chat_shortcut_enabled: bool,
    #[serde(default = "default_true")]
    pub notes_shortcut_enabled: bool,
    #[serde(default = "default_true")]
    pub shot_shortcut_enabled: bool,
    /// 历史兼容字段（GIF 录制已并入截图工具栏，不再有独立开关）
    #[serde(default = "default_true")]
    pub recorder_shortcut_enabled: bool,
    /// 剪贴板历史最大条数（含置顶；置顶豁免自动清理但计入上限）
    pub clipboard_max_items: i64,
    /// 非置顶记录的保留天数
    pub clipboard_ttl_days: i64,
    /// 是否暂停记录（暂停期间复制内容不写入历史）
    pub clipboard_paused: bool,
    /// 粘贴快捷键方式：auto(自动检测终端) / ctrl_v / ctrl_shift_v / shift_insert
    #[serde(default = "default_paste_method")]
    pub clipboard_paste_method: String,
    /// 速达网页条目默认打开方式：panel(主窗内嵌面板) / window(独立应用内浏览器窗口) / system(系统默认浏览器)
    #[serde(default = "default_suda_web_open_mode")]
    pub suda_web_open_mode: String,
    /// 工作台「自定义速达」槽位内容配置（suda1..suda4，见 struct 注释）
    #[serde(default)]
    pub suda_custom_modules: Vec<SudaCustomModuleConfig>,
    /// 工作台「系统资源」卡片显示的指标 id 列表（顺序即展示顺序；空 = 未自定义，
    /// 前端回退内置默认。纯前端读写经 save_config 整体落盘，后端不解释字段含义）
    #[serde(default)]
    pub sys_monitor_metrics: Vec<String>,
    /// 速达内嵌面板是否显示工具栏（地址栏 + 前进/后退/刷新；默认不显示，
    /// 隐藏时整个面板区域只渲染网页，返回速达走左侧导航）
    #[serde(default)]
    pub suda_panel_toolbar: bool,
    /// 速达卡片/图标全局缩放档位（issue #37）：0.6 特小 / 0.8 小 / 1.0 标准 / 1.2 大 / 1.4 特大。
    /// 分区级可经 resource_zones.scale 覆盖（null = 跟随此全局值）
    #[serde(default = "one")]
    pub suda_icon_scale: f64,
    /// 速达分区统一尺寸（卡片格数，issue #62）：顶部「分区尺寸」选择器写入并批量应用，
    /// 新建分区也采用它；非法值经 normalize 钳到 1–12。分区仍可单独 resize 覆盖
    #[serde(default = "default_suda_zone_cols")]
    pub suda_zone_cols: i64,
    /// 速达分区统一尺寸的行数（与 suda_zone_cols 配套）
    #[serde(default = "default_suda_zone_rows")]
    pub suda_zone_rows: i64,
    /// 工作台「最近使用」卡片的手动排序（资源 id 序，2026-12-16）：空 = 从未拖过，按启动
    /// 时间自动排；非空 = 列表里的条目固定为此顺序。纯前端读写经 save_config 整体落盘
    #[serde(default)]
    pub recent_manual_order: Vec<i64>,
    /// 「最近使用」最近一次手动排序的时刻（毫秒时间戳，与 recent_manual_order 配套）：
    /// 排序后启动时间晚于它的条目算「新启动」，插到手动序之前；早于它的（拖拽时就没显示出来
    /// 的旧条目）排在手动序之后。口径唯一实现在前端 utils/recentOrder.ts
    #[serde(default)]
    pub recent_manual_at: i64,
    /// 记录剪贴板图片（复制图片时落盘快照进历史，默认开启）
    #[serde(default = "default_true")]
    pub clipboard_image_enabled: bool,
    /// 记录剪贴板文件（复制文件时记录路径进历史，默认开启）
    #[serde(default = "default_true")]
    pub clipboard_file_enabled: bool,
    /// 全局字体缩放系数（0.85–1.30，默认 1.0）
    #[serde(default = "one")]
    pub font_scale: f64,
    /// 便签模块字体缩放系数（相对全局的额外缩放，默认 1.0）
    #[serde(default = "one")]
    pub font_sticky: f64,
    /// 速记模块字体缩放系数（默认 1.0）
    #[serde(default = "one")]
    pub font_notes: f64,
    /// 速记回收站保留天数（0 = 永久保留，默认）。启动时与设置变更时按此清理回收站
    #[serde(default)]
    pub note_trash_retention_days: i64,
    /// 提示词模块字体缩放系数（默认 1.0）
    #[serde(default = "one")]
    pub font_prompt: f64,
    /// 待办模块字体缩放系数（默认 1.0）
    #[serde(default = "one")]
    pub font_todo: f64,
    /// 速记编辑器模式：wysiwyg（实时预览，默认）/ split（分屏预览）/ source（源码）。
    /// 按用户记住，不按单篇笔记。非法值由前端读入时归一为 wysiwyg。
    #[serde(default = "default_note_editor_mode")]
    pub note_editor_mode: String,
    /// 速记 AI 深度整理使用的模型（设置「功能 → 速记」）：''=自动（平台额度可用优先走平台，
    /// 否则默认模型）；`x-hub 平台`=平台负载切换；`platform:<模型名>`=指定平台模型；
    /// 其余=自备模型**条目 id**（老配置存的模型名仍按名字兼容）。失效（被删/下架）由
    /// commands::resolve_note_ai_model 回落自动。
    #[serde(default)]
    pub note_ai_model: String,
    /// service 扩展运行时策略：auto（自动检测，默认）/ builtin（始终内置）/ system（始终系统）
    #[serde(default = "default_runtime_strategy")]
    pub runtime_strategy: String,
    /// 全局自动信任 service 扩展（默认关闭）：开启后新装/更新版本的 service 扩展无需逐个
    /// 「去授权」即可运行本地后端。⚠️ 显式拒绝优先：某扩展在弹窗里被用户单独关掉
    /// 「运行本地后端」时，即使本开关开着也不放行（见 extension::permission_granted）
    #[serde(default)]
    pub service_auto_trust: bool,
    /// 固定到左侧栏的扩展 id 列表（点击侧栏菜单即在主区打开对应扩展）
    #[serde(default)]
    pub sidebar_extensions: Vec<String>,
    /// 扩展「默认打开方式」映射：extId → view / window / drawer（未设置时默认 view）
    #[serde(default)]
    pub extension_open_modes: std::collections::HashMap<String, String>,
    /// 扩展「链接打开方式」映射：extId → inapp（应用内浏览器，默认）/ browser（系统默认浏览器）。
    /// 门控 runtime.openExternal：扩展页里的外链按此分流
    #[serde(default)]
    pub extension_link_modes: std::collections::HashMap<String, String>,
    /// 扩展常驻后台（extId 列表）：开启后该扩展的 view 实例切页不销毁（本会话首次打开起
    /// 常驻，应用重启后不自动恢复）。纯前端读写经 save_config 落盘，上限由前端把关。
    #[serde(default)]
    pub extension_keep_alive: Vec<String>,
    /// 扩展随应用启动（extId 列表）：常驻的加强项——应用启动后自动挂载常驻实例，无需先
    /// 打开一次。UI 上是「常驻后台」的子选项（语义上隐含常驻）
    #[serde(default)]
    pub extension_autostart: Vec<String>,
    /// 标题栏小部件边框（默认开）：扩展推上标题栏的小部件是否带底座
    /// （玻璃底 + 描边整块），关掉后内容直接浮在标题栏上。纯前端读写经
    /// save_config 落盘（设置 → 外观）
    #[serde(default = "default_true")]
    pub titlebar_widget_border: bool,
    /// 标题栏小部件位置映射（extId → left/center/right）：三个显示位最多同显 3 个
    /// （左/中/右各一），缺省居中；同位后到者胜。纯前端读写经 save_config 落盘
    /// （设置 → 外观「标题栏小部件」）
    #[serde(default)]
    pub titlebar_widget_positions: std::collections::HashMap<String, String>,
    /// 扩展中心「已安装 / 我的扩展」列表的点击行为（两种用户习惯，做成可配）：
    /// `detail`（默认）= 点行打开详情、右侧 ▶ 按钮打开扩展；`open` = 点行直接打开、右侧改 ⋯ 按钮看详情
    #[serde(default = "default_extension_row_click")]
    pub extension_row_click: String,
    /// ⚠️ **已废弃、不再被读取**（v0.6.1）：市场清单地址的唯一真相源是内置常量
    /// [`market_registry_url`]——从 v0.6.1 起客户端**不再直连对象存储**，清单/包/截图一律走
    /// 平台服务端接口（`x-hub-server` 的 `src/modules/market`，服务端再代理 COS）。
    /// 字段保留只为兼容旧 `app.json`：读到即被 [`migrate_legacy_endpoints`] 归一为服务端地址并落盘。
    /// 不要再从它读地址（要恢复「自建分发可配置」时，请连同设置入口一起加回来）。
    #[serde(default)]
    pub market_endpoint: String,
    /// ⚠️ **已废弃、不再被读取**（v0.6.x）：曾经是「开发者模式」总开关，现在**登记即加载**——
    /// 加进「我的扩展」的本机源码目录一律直挂（见 docs/adr/0005 的 v0.6.x 修订）。
    /// 字段保留只为兼容旧 `app.json` 里残留的 false，读到即忽略；不要再恢复读取。
    #[serde(default)]
    pub dev_mode_enabled: bool,
    /// ⚠️ **已废弃、不再被读取**：x-hub 平台服务端地址的唯一真相源是内置常量
    /// `DEFAULT_SERVER_URL`（v0.5.6 起平台域名正式启用，设置页不再提供地址入口，见约定 52）。
    /// 字段保留只为兼容旧 `app.json`（其中可能残留开发期的临时地址），读到即忽略——
    /// 若哪天又需要可配置，请连同设置入口一起加回来，不要只恢复读取。
    #[serde(default)]
    pub server_url: String,
    /// 「我的扩展」：本机扩展源码目录列表（绝对路径，目录须含 manifest.json）。
    /// 登记即加载（无需开关）；⚠️ 这些目录会被动态加入资产协议作用域，只暴露给扩展内容协议；
    /// 不要添加敏感目录。见 docs/adr/0005-developer-mode-local-source-mount.md
    #[serde(default)]
    pub dev_extensions: Vec<String>,
    /// 扩展开发技能包（Skills）的自定义安装根目录（自动探测的助手目录之外的 skills 根）。
    /// 安装到自定义目录时登记，供设置 →「扩展 → Skills」列出；只解除登记时见 `remove_skill_root`。
    #[serde(default)]
    pub skill_roots: Vec<String>,
    /// 开机自启动（登录 Windows 时自动驻留托盘）
    #[serde(default)]
    pub run_at_startup: bool,
    /// ⚠️ **已废弃、不再被读取**（v0.6.1）：升级清单地址的唯一真相源是内置常量
    /// [`update_manifest_url`]（同样走平台服务端接口，见 `market_endpoint` 字段注释）。
    /// 字段保留只为兼容旧 `app.json`，读到即被 [`migrate_legacy_endpoints`] 归一并落盘。
    #[serde(default)]
    pub update_endpoint: String,
    /// 自动升级总开关（默认开启）：关闭后不再发起版本检查
    #[serde(default = "default_true")]
    pub auto_update_enabled: bool,
    /// 静默检查更新频率（小时，默认 4）
    #[serde(default = "default_update_interval_hours")]
    pub update_interval_hours: u64,
    /// 用户「跳过此版本」记录的版本号（空 = 未跳过）；check 命中时若与清单版本一致则不再提示
    #[serde(default)]
    pub skipped_update_version: String,
    /// 「稍后再提示」暂停到点（epoch 毫秒，0 = 未暂停）：到期前自动检查不弹更新弹窗
    #[serde(default)]
    pub update_snooze_until_ms: i64,
    /// 桌面悬浮球总开关（ADR 0004，默认开启）：主窗口隐藏时在桌面显示悬浮球
    #[serde(default = "default_true")]
    pub floating_ball_enabled: bool,
    /// 悬浮球贴边自动隐藏：拖到屏幕边缘附近松手 → 球心落在屏边，只露出半个球体；
    /// 悬停时球体完整滑出。取代旧「贴边吸附」（用户反馈吸附从未生效，改为本交互）。
    /// alias：v0.5.2 及更早字段名为 floating_ball_snap，用户显式关闭过的偏好经别名
    /// 自动迁移（同 theme→theme_mode 先例），否则升级后被丢弃回落 default_true
    #[serde(default = "default_true", alias = "floating_ball_snap")]
    pub floating_ball_auto_hide: bool,
    /// 与主窗口同时显示：默认 false = 球仅在主窗隐藏/最小化时出现；
    /// 开启后球常驻桌面，主窗显示也不隐藏（sync_with_main 读此字段联动）
    #[serde(default)]
    pub floating_ball_with_main: bool,
    /// 环形快捷菜单按钮 id 列表（view:xxx / act:xxx，去重后最多 8 个，见 floating_ball.rs）
    #[serde(default = "default_floating_ball_buttons")]
    pub floating_ball_buttons: Vec<String>,
    /// 悬浮球窗口位置（物理 px，拖拽松手后由后端记忆；与倒计时浮窗同约定）
    #[serde(default)]
    pub floating_ball_x: Option<f64>,
    #[serde(default)]
    pub floating_ball_y: Option<f64>,
    /// 悬浮球静止态保持转动（炫酷模式，默认关）：true = 陀螺环常转 + canvas 满帧
    /// （v0.6.2 及以前的行为，更耗电发热）；false = 静止时环暂停 + canvas 降 24fps
    /// （笔记本发热治理，见 FloatingBallWindow 的 rings-idle / IDLE_FPS）
    #[serde(default)]
    pub floating_ball_idle_spin: bool,
}

fn one() -> f64 {
    1.0
}

fn default_paste_method() -> String {
    "auto".to_string()
}

/// 速达网页默认打开方式：内嵌面板（ADR 0011 2026-09-25 拍板：默认落点 = 面板，可设置）
fn default_suda_web_open_mode() -> String {
    "panel".to_string()
}

/// 全局搜索呼出快捷键默认值（与 shortcut.rs 的 DEFAULT_SEARCH_SHORTCUT 同源）
fn default_search_shortcut() -> String {
    crate::shortcut::DEFAULT_SEARCH_SHORTCUT.to_string()
}

/// AI 对话呼出快捷键默认值（与 shortcut.rs 的 DEFAULT_CHAT_SHORTCUT 同源）
fn default_chat_shortcut() -> String {
    crate::shortcut::DEFAULT_CHAT_SHORTCUT.to_string()
}

/// 速记呼出快捷键默认值（与 shortcut.rs 的 DEFAULT_NOTES_SHORTCUT 同源）
fn default_notes_shortcut() -> String {
    crate::shortcut::DEFAULT_NOTES_SHORTCUT.to_string()
}

/// 截图呼出快捷键默认值（与 shortcut.rs 的 DEFAULT_SHOT_SHORTCUT 同源）
fn default_shot_shortcut() -> String {
    crate::shortcut::DEFAULT_SHOT_SHORTCUT.to_string()
}

/// 历史字段默认值（与 shortcut.rs 的 DEFAULT_RECORDER_SHORTCUT 同源；不再注册热键）
fn default_recorder_shortcut() -> String {
    crate::shortcut::DEFAULT_RECORDER_SHORTCUT.to_string()
}

/// GIF 录制默认帧率 20fps（BitBlt 采集几 ms/帧，20 已流畅；体积敏感再手动降档）
fn default_recorder_fps() -> u32 {
    20
}

/// 通知驻留时长默认 5 秒
fn default_notice_duration_ms() -> i64 {
    5000
}

/// 速达分区统一尺寸默认 3×2（卡片格数）
fn default_suda_zone_cols() -> i64 {
    3
}

fn default_suda_zone_rows() -> i64 {
    2
}

fn default_chat_panel_opacity() -> f64 {
    1.0
}

fn default_chat_panel_side() -> String {
    "right".to_string()
}

fn default_chat_panel_height() -> f64 {
    380.0
}

fn default_chat_window_width() -> f64 {
    460.0
}

fn default_chat_window_height() -> f64 {
    640.0
}

fn default_true() -> bool {
    true
}

fn default_agent_permission_mode() -> String {
    "ask".to_string()
}

fn default_agent_compact_threshold_chars() -> u32 {
    80_000
}

fn default_agent_compact_keep_turns() -> u32 {
    3
}

fn default_agent_turn_timeout_secs() -> u64 {
    600
}

fn default_agent_turn_token_budget() -> i64 {
    // 口径 = 未缓存输入 + 输出（缓存命中的 input 不计入）；50 万 token 给复杂改文件任务留足轮次
    500_000
}

fn default_wallpaper_veil() -> f64 {
    0.3
}

/// 侧边栏展开态默认宽度（px）：与旧版硬编码的 220px 一致，老配置升级后观感不变
fn default_sidebar_width() -> f64 {
    220.0
}

fn default_quote_source() -> String {
    "online".to_string()
}

fn default_runtime_strategy() -> String {
    "auto".to_string()
}

fn default_note_editor_mode() -> String {
    "wysiwyg".to_string()
}

fn default_extension_row_click() -> String {
    "detail".to_string()
}

/// x-hub 平台服务端地址（账号登录 / 平台额度 / 申请开发者 / 发布扩展 / 市场清单 / 升级清单都基于它）。
///
/// **唯一真相源，且刻意不可配置**：正式域名启用后，设置页的「服务器地址」入口已移除
/// （见约定 52）。此前可配置是为了开发期临时指向本机联调地址，代价是老用户机器上
/// 残留的临时地址会在正式域名上线后继续生效、而界面上又没有入口可以改回来。
///
/// v0.6.1 起为 `https`：域名已于 2026-09-17 上 Let's Encrypt 证书（http 会 301 到 https），
/// 账号 token、市场清单、升级包与 AI 请求不再明文过网。
pub const DEFAULT_SERVER_URL: &str = "https://x-hub.xfactor.top";

/// 市场清单接口路径（服务端代理，客户端不再知道 COS 在哪里）。
pub const MARKET_REGISTRY_PATH: &str = "/api/v1/market/registry";

/// 市场安装上报接口路径（匿名 fire-and-forget；服务端按「机器 × 扩展」去重计数）。
pub const MARKET_INSTALL_PATH: &str = "/api/v1/market/install";

/// 应用升级清单接口路径（同上）。
pub const UPDATE_MANIFEST_PATH: &str = "/api/v1/app/update";

/// 市场清单地址（平台服务端接口，`.sig` 为同级 `{url}.sig`）。
pub fn market_registry_url() -> String {
    format!("{DEFAULT_SERVER_URL}{MARKET_REGISTRY_PATH}")
}

/// 市场安装上报地址（与清单同源；失败静默，不影响安装本身）。
pub fn market_install_url() -> String {
    format!("{DEFAULT_SERVER_URL}{MARKET_INSTALL_PATH}")
}

/// 应用升级清单地址（平台服务端接口，`.sig` 为同级 `{url}.sig`）。
pub fn update_manifest_url() -> String {
    format!("{DEFAULT_SERVER_URL}{UPDATE_MANIFEST_PATH}")
}

fn default_update_interval_hours() -> u64 {
    4
}

/// 环形菜单默认 6 个按钮（ADR 0004）：工作台 / 速记 / 速达 / 全局搜索 / 剪贴板 / 设置
pub fn default_floating_ball_buttons() -> Vec<String> {
    [
        "view:dashboard",
        "view:notes",
        "view:suda",
        "act:search",
        "act:clipboard",
        "view:settings",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

/// 自定义布局方案的最大保存数量，前后端都按固定槽位口径限制。
pub const MAX_DASHBOARD_LAYOUT_PRESETS: usize = 3;

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            theme_mode: "light".to_string(),
            theme_preset: "indigo".to_string(),
            accent_color: None,
            wallpaper_path: String::new(),
            wallpaper_blur: true,
            wallpaper_veil: default_wallpaper_veil(),
            wallpaper_immersive: false,
            glass_opacity: 1.0,
            workbench_rounded: true,
            sidebar_toggle: false,
            sidebar_width: default_sidebar_width(),
            window: WindowState::default(),
            global_shortcut: crate::shortcut::DEFAULT_TOGGLE_SHORTCUT.to_string(),
            dashboard_mid_content: "countdown".to_string(),
            dashboard_layout: String::new(),
            dashboard_default_layout: String::new(),
            dashboard_layout_presets: Vec::new(),
            countdown_sound: false,
            clock_quote: String::new(),
            notice_duration_ms: default_notice_duration_ms(),
            online_enabled: true,
            sync_auto_enabled: false,
            agent_permission_mode: default_agent_permission_mode(),
            agent_about_me: String::new(),
            agent_prompt_on_dangerous: false,
            agent_ext_tools_enabled: true,
            agent_ext_tool_grants: std::collections::HashMap::new(),
            agent_compact_threshold_chars: default_agent_compact_threshold_chars(),
            agent_compact_keep_turns: default_agent_compact_keep_turns(),
            agent_turn_budget_enabled: false,
            agent_turn_timeout_secs: default_agent_turn_timeout_secs(),
            agent_turn_token_budget: default_agent_turn_token_budget(),
            webview_mem_low_on_hide: true,
            weather_city: String::new(),
            weather_lat: 0.0,
            weather_lng: 0.0,
            quote_source: "online".to_string(),
            chat_models: default_chat_models(),
            embedding_provider_name: String::new(),
            embedding_base_url: String::new(),
            embedding_model: String::new(),
            embedding_dim: None,
            rerank_provider_name: String::new(),
            rerank_base_url: String::new(),
            rerank_model: String::new(),
            knowledge_context_enabled: false,
            knowledge_context_model: String::new(),
            knowledge_parent_child_enabled: false,
            chat_panel_width: 450.0,
            chat_panel_open: false,
            chat_panel_side: "right".to_string(),
            chat_panel_height: 380.0,
            chat_panel_opacity: 1.0,
            chat_window_mode: false,
            chat_selected_model: String::new(),
            chat_window_width: default_chat_window_width(),
            chat_window_height: default_chat_window_height(),
            chat_window_x: None,
            chat_window_y: None,
            chat_window_pinned: false,
            clipboard_shortcut: crate::shortcut::DEFAULT_CLIPBOARD_SHORTCUT.to_string(),
            search_shortcut: crate::shortcut::DEFAULT_SEARCH_SHORTCUT.to_string(),
            chat_shortcut: crate::shortcut::DEFAULT_CHAT_SHORTCUT.to_string(),
            notes_shortcut: crate::shortcut::DEFAULT_NOTES_SHORTCUT.to_string(),
            shot_shortcut: crate::shortcut::DEFAULT_SHOT_SHORTCUT.to_string(),
            recorder_shortcut: crate::shortcut::DEFAULT_RECORDER_SHORTCUT.to_string(),
            recorder_save_dir: String::new(),
            recorder_fps: 20,
            global_shortcut_enabled: true,
            clipboard_shortcut_enabled: true,
            search_shortcut_enabled: true,
            chat_shortcut_enabled: true,
            notes_shortcut_enabled: true,
            shot_shortcut_enabled: true,
            recorder_shortcut_enabled: true,
            clipboard_max_items: 500,
            clipboard_ttl_days: 7,
            clipboard_paused: false,
            clipboard_paste_method: "auto".to_string(),
            suda_web_open_mode: "panel".to_string(),
            suda_custom_modules: Vec::new(),
            sys_monitor_metrics: Vec::new(),
            suda_panel_toolbar: false,
            suda_icon_scale: 1.0,
            suda_zone_cols: 3,
            suda_zone_rows: 2,
            recent_manual_order: Vec::new(),
            recent_manual_at: 0,
            clipboard_image_enabled: true,
            clipboard_file_enabled: true,
            font_scale: 1.0,
            font_sticky: 1.0,
            font_notes: 1.0,
            note_trash_retention_days: 0,
            font_prompt: 1.0,
            font_todo: 1.0,
            note_editor_mode: default_note_editor_mode(),
            note_ai_model: String::new(),
            runtime_strategy: "auto".to_string(),
            service_auto_trust: false,
            sidebar_extensions: Vec::new(),
            extension_open_modes: std::collections::HashMap::new(),
            extension_link_modes: std::collections::HashMap::new(),
            extension_keep_alive: Vec::new(),
            extension_autostart: Vec::new(),
            titlebar_widget_border: true,
            titlebar_widget_positions: std::collections::HashMap::new(),
            extension_row_click: default_extension_row_click(),
            // 废弃字段（不再被读取）：市场清单地址真相源是 config::market_registry_url()
            market_endpoint: String::new(),
            dev_mode_enabled: false, // 已废弃字段：仅为兼容旧 app.json 保留，不再读取
            dev_extensions: Vec::new(),
            skill_roots: Vec::new(),
            // 废弃字段（不再被读取）：地址真相源是 DEFAULT_SERVER_URL，见字段注释
            server_url: String::new(),
            run_at_startup: false,
            // 废弃字段（不再被读取）：升级清单地址真相源是 config::update_manifest_url()
            update_endpoint: String::new(),
            auto_update_enabled: true,
            update_interval_hours: default_update_interval_hours(),
            skipped_update_version: String::new(),
            update_snooze_until_ms: 0,
            floating_ball_enabled: true,
            floating_ball_auto_hide: true,
            floating_ball_with_main: false,
            floating_ball_buttons: default_floating_ball_buttons(),
            floating_ball_x: None,
            floating_ball_y: None,
            floating_ball_idle_spin: false,
        }
    }
}

/// 预置一条 DeepSeek 官方配置作为开箱即用示例（用户可删可改可加）
pub fn default_chat_models() -> Vec<ChatModelConfig> {
    vec![ChatModelConfig {
        id: "deepseek-default".to_string(),
        name: "DeepSeek".to_string(),
        provider_name: "DeepSeek".to_string(),
        base_url: "https://api.deepseek.com/v1".to_string(),
        model: "deepseek-v4-flash".to_string(),
        api_key: String::new(),
        is_default: true,
        has_api_key: false,
        supports_vision: false,
        thinking_mode: String::new(),
        extra_body: String::new(),
        context_window_tokens: 0,
        model_type: "chat".into(),
    }]
}

pub fn config_dir() -> PathBuf {
    // 配置与数据库同挂数据根：更改数据目录后 app.json 也随数据走，
    // U 盘便携时配置一并继承（数据根解析见 paths.rs）
    crate::paths::data_root().to_path_buf()
}

pub fn config_file() -> PathBuf {
    config_dir().join("app.json")
}

pub fn load() -> AppConfig {
    load_from(&config_file())
}

pub fn load_from(path: &Path) -> AppConfig {
    match fs::read_to_string(path) {
        Ok(content) => match serde_json::from_str::<AppConfig>(&content) {
            Ok(config) => {
                let mut config = config;
                // 迁移结果必须落盘：只改内存的话每次启动都会重新迁移，
                // 磁盘上那份已停用的地址永远留着（用户手工看一眼还是会被误导）。
                if normalize(&mut config) {
                    if let Err(e) = save_to(&config, path) {
                        log::warn!("配置迁移结果写入失败（本次仍按迁移后的值运行）: {e}");
                    }
                }
                config
            }
            Err(_) => {
                // 配置文件损坏：备份并回退默认
                let _ = fs::copy(path, path.with_extension("json.bak"));
                let default = AppConfig::default();
                let _ = save_to(&default, path);
                default
            }
        },
        Err(_) => AppConfig::default(),
    }
}

/// 旧默认语录「日拱一卒」迁移：v0.1.19 起语录改为随机名言金句，
/// 旧默认值视为「未自定义」，置空以启用随机金句。
///
/// 返回值 = 是否有改动（有则调用方负责落盘）。
fn normalize(config: &mut AppConfig) -> bool {
    let mut changed = false;
    if config.clock_quote == "日拱一卒，功不唐捐。" {
        config.clock_quote = String::new();
        changed = true;
    }
    if config.dashboard_layout_presets.len() > MAX_DASHBOARD_LAYOUT_PRESETS {
        config
            .dashboard_layout_presets
            .truncate(MAX_DASHBOARD_LAYOUT_PRESETS);
        changed = true;
    }
    if migrate_legacy_endpoints(config) {
        changed = true;
    }
    // 速达分区统一尺寸：越界值钳到 1–12（手改 app.json / 旧版本迁移兜底）
    if !(1..=12).contains(&config.suda_zone_cols) {
        config.suda_zone_cols = config.suda_zone_cols.clamp(1, 12);
        changed = true;
    }
    if !(1..=12).contains(&config.suda_zone_rows) {
        config.suda_zone_rows = config.suda_zone_rows.clamp(1, 12);
        changed = true;
    }
    changed
}

/// `market_endpoint` / `update_endpoint` 两个字段自 v0.6.1 起**已废弃不再被读取**（清单地址
/// 由 [`market_registry_url`] / [`update_manifest_url`] 按服务端地址拼），但老 `app.json`
/// 里会残留 R2/COS 时代的地址：0.6.0 及更早的安装升级上来后，文件里的旧地址与程序实际
/// 行为不一致，人工排查时会被误导（表现为「市场源异常：…404」但界面无从自救）。
/// 这里把任何非服务端的残留值一句话归一并落盘；空值同样归一，保证文件里始终是当前真相。
fn migrate_legacy_endpoints(config: &mut AppConfig) -> bool {
    let mut changed = false;
    let registry = market_registry_url();
    if config.market_endpoint.trim() != registry {
        if !config.market_endpoint.trim().is_empty() {
            log::info!(
                "市场源字段已废弃（v0.6.1 起走服务端接口），{} → {}",
                config.market_endpoint,
                registry
            );
        }
        config.market_endpoint = registry;
        changed = true;
    }
    let manifest = update_manifest_url();
    if config.update_endpoint.trim() != manifest {
        if !config.update_endpoint.trim().is_empty() {
            log::info!(
                "更新源字段已废弃（v0.6.1 起走服务端接口），{} → {}",
                config.update_endpoint,
                manifest
            );
        }
        config.update_endpoint = manifest;
        changed = true;
    }
    changed
}

/// 后端管理的字段清单（`merge_disk_authoritative` 保留哪些字段）。
///
/// 判定标准：**只由后端命令写盘、前端不回写**（前端 `state.config` 是启动快照）。
/// 新增这类字段时必须同步两处：① `merge_disk_authoritative` 里合并它；
/// ② 这里登记名字 —— 回归测试 `merge_keeps_backend_managed_fields` 逐个按此清单断言，
/// 漏了任何一步都会红（这个坑踩过两次，两次都是用户升级后才发现的）。
#[cfg(test)]
const BACKEND_MANAGED_FIELDS: &[&str] = &[
    // AI 对话模型配置：只经 save_chat_models 变更
    "chat_models",
    // 知识库检索设置：只经 kb / embedding / rerank 专用命令变更（Key 在钥匙串）
    "embedding_provider_name",
    "embedding_base_url",
    "embedding_model",
    "embedding_dim",
    "rerank_provider_name",
    "rerank_base_url",
    "rerank_model",
    "knowledge_context_enabled",
    "knowledge_context_model",
    "knowledge_parent_child_enabled",
    // AI 对话独立窗：开关经 chat_window_save_mode、几何由拖拽/缩放记忆
    "chat_window_mode",
    "chat_window_width",
    "chat_window_height",
    "chat_window_x",
    "chat_window_y",
    "chat_window_pinned",
    // 悬浮球：开关经 save_settings、位置由 drag_end 记忆
    "floating_ball_enabled",
    "floating_ball_auto_hide",
    "floating_ball_with_main",
    "floating_ball_buttons",
    "floating_ball_x",
    "floating_ball_y",
    "floating_ball_idle_spin",
    // 「我的扩展」本机源码目录：只经 add/remove_dev_extension 变更
    "dev_extensions",
    "dev_mode_enabled",
    // Skills 自定义安装根：只经 install_skill / remove_skill_root 变更
    "skill_roots",
    // 「跳过此版本」：只经 skip_update_version 变更
    "skipped_update_version",
    // 「稍后再提示」暂停到期时间：只经 snooze_update 变更
    "update_snooze_until_ms",
    // 已废弃的两个端点字段（v0.6.1）：真相源是内置常量，只由 migrate_legacy_endpoints 归一
    "market_endpoint",
    "update_endpoint",
];

/// `save_config` 的「以磁盘为准」合并（**纯函数，便于回归测试**）：把前端整份提交的配置
/// 与磁盘上的当前配置合并，后端管理的字段一律取磁盘值，其余（用户可编辑项）以前端提交为准。
///
/// 为什么必须这样：前端提交的是**启动快照**（`state.config`），既不认识也不会回写这些后端字段，
/// 让它们跟着快照落盘就等于「保存任意设置 = 把这些字段回滚到启动时刻」。最迷惑的一次是
/// 「加完源码目录顺手把卡片拖进工作台」→ `setDashboardLayout` 整份保存 → 刚加的扩展从
/// 「我的扩展」里凭空消失（扩展其实还在运行、卡片也还在）。
pub fn merge_disk_authoritative(merged: &mut AppConfig, disk: &AppConfig) {
    // 独立窗几何/开关（chat_window::preserve_disk_fields）
    crate::chat_window::preserve_disk_fields(merged, disk);
    merged.chat_models = disk.chat_models.clone();
    // 知识库检索设置：前端只走专用命令读写；这里防「保存任意设置」用启动快照把它们冲掉
    merged.embedding_provider_name = disk.embedding_provider_name.clone();
    merged.embedding_base_url = disk.embedding_base_url.clone();
    merged.embedding_model = disk.embedding_model.clone();
    merged.embedding_dim = disk.embedding_dim;
    merged.rerank_provider_name = disk.rerank_provider_name.clone();
    merged.rerank_base_url = disk.rerank_base_url.clone();
    merged.rerank_model = disk.rerank_model.clone();
    merged.knowledge_context_enabled = disk.knowledge_context_enabled;
    merged.knowledge_context_model = disk.knowledge_context_model.clone();
    merged.knowledge_parent_child_enabled = disk.knowledge_parent_child_enabled;
    merged.floating_ball_enabled = disk.floating_ball_enabled;
    merged.floating_ball_auto_hide = disk.floating_ball_auto_hide;
    merged.floating_ball_with_main = disk.floating_ball_with_main;
    merged.floating_ball_buttons = disk.floating_ball_buttons.clone();
    merged.floating_ball_x = disk.floating_ball_x;
    merged.floating_ball_y = disk.floating_ball_y;
    merged.floating_ball_idle_spin = disk.floating_ball_idle_spin;
    merged.dev_extensions = disk.dev_extensions.clone();
    // 已废弃字段（登记即加载后不再读取），仍以磁盘为准以免被快照写回
    merged.dev_mode_enabled = disk.dev_mode_enabled;
    // 已废弃的两个端点字段（v0.6.1）：前端启动快照里已经没有它们，不合并就会把磁盘上
    // 归一后的服务端地址覆盖成空串（行为无影响，但文件里会来回翻烧饼）
    merged.market_endpoint = disk.market_endpoint.clone();
    merged.update_endpoint = disk.update_endpoint.clone();
    merged.skill_roots = disk.skill_roots.clone();
    merged.skipped_update_version = disk.skipped_update_version.clone();
    // 「稍后再提示」到期时间由 snooze_update 命令独占写盘，前端快照里只有启动时的旧值；
    // 不合并的话，暂停窗口内保存任意设置（save_config 整份快照落盘）都会把它冲回旧值，
    // 「稍后再提示」被悄悄取消、更新弹窗下一轮自动检查又弹出来
    merged.update_snooze_until_ms = disk.update_snooze_until_ms;
}

pub fn save(config: &AppConfig) -> Result<(), String> {
    save_to(config, &config_file())
}

pub fn save_to(config: &AppConfig, path: &Path) -> Result<(), String> {
    let dir = path
        .parent()
        .ok_or_else(|| "配置目录无效".to_string())?;
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let tmp_path = path.with_extension("json.tmp");
    let json = serde_json::to_string_pretty(config).map_err(|e| e.to_string())?;
    // 原子写入：临时文件 + rename
    let mut tmp = fs::File::create(&tmp_path).map_err(|e| e.to_string())?;
    tmp.write_all(json.as_bytes()).map_err(|e| e.to_string())?;
    tmp.sync_all().map_err(|e| e.to_string())?;
    fs::rename(&tmp_path, path).map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config() {
        let c = AppConfig::default();
        assert_eq!(c.theme_mode, "light");
        assert_eq!(c.theme_preset, "indigo");
        assert!(c.accent_color.is_none());
        assert!(!c.sidebar_toggle);
        // 侧栏宽度默认 220（与旧版硬编码一致，升级后观感不变）
        assert_eq!(c.sidebar_width, 220.0);
        assert_eq!(c.window.width, 1400.0);
        assert!(!c.window.always_on_top);
        assert_eq!(c.global_shortcut, crate::shortcut::DEFAULT_TOGGLE_SHORTCUT);
        assert_eq!(c.dashboard_mid_content, "countdown");
        assert!(c.dashboard_layout_presets.is_empty());
        assert_eq!(c.note_editor_mode, "wysiwyg");
    }

    #[test]
    fn note_editor_mode_missing_falls_back_to_wysiwyg() {
        let mut value = serde_json::to_value(AppConfig::default()).unwrap();
        value.as_object_mut().unwrap().remove("note_editor_mode");
        let loaded: AppConfig = serde_json::from_value(value).unwrap();
        assert_eq!(loaded.note_editor_mode, "wysiwyg");
    }

    #[test]
    fn auto_update_default_consistent_across_serde_and_default_impl() {
        // 两级默认值必须一致：serde 字段默认（app.json 缺字段时取 default_true）与
        // Default impl（首次生成/文件损坏回退）若漂移，会出现「新装用户与老用户升级后
        // 的默认行为不同」——曾在外部反馈（2026-10-01）中作为问题 3 提出，此处锁住
        assert_eq!(default_true(), true);
        assert!(AppConfig::default().auto_update_enabled);
        let from_empty: AppConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(
            from_empty.auto_update_enabled,
            AppConfig::default().auto_update_enabled
        );
    }

    #[test]
    fn save_to_and_load_from_roundtrip() {
        let mut config = AppConfig::default();
        config.theme_mode = "dark".to_string();
        config.theme_preset = "midnight".to_string();
        config.accent_color = Some("#8b8bff".to_string());
        config.sidebar_toggle = true;
        config.sidebar_width = 288.0;
        config.window.width = 1280.0;
        config.window.x = Some(100.0);
        config.window.always_on_top = true;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.json");
        save_to(&config, &path).unwrap();

        let loaded = load_from(&path);
        assert_eq!(loaded.theme_mode, "dark");
        assert_eq!(loaded.theme_preset, "midnight");
        assert_eq!(loaded.accent_color.as_deref(), Some("#8b8bff"));
        assert!(loaded.sidebar_toggle);
        assert_eq!(loaded.sidebar_width, 288.0);
        assert_eq!(loaded.window.width, 1280.0);
        assert_eq!(loaded.window.x, Some(100.0));
        assert!(loaded.window.always_on_top);
    }

    #[test]
    fn corrupted_config_falls_back_to_default() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.json");
        fs::write(&path, "not valid json {{{").unwrap();
        let loaded = load_from(&path);
        assert_eq!(loaded.theme_mode, "light");
        assert!(path.with_extension("json.bak").exists());
    }

    #[test]
    fn missing_config_returns_default() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nonexistent.json");
        let loaded = load_from(&path);
        assert_eq!(loaded.theme_mode, "light");
    }

    #[test]
    fn old_config_without_sidebar_width_falls_back_to_220() {
        // 老 app.json 没有 sidebar_width 字段：必须靠 serde 字段级 default 回落到 220，
        // 而不是 0（0 会让展开态侧栏宽 0、内容区错位）
        let old_json = serde_json::json!({
            "theme_mode": "light",
            "sidebar_toggle": true,
            "window": { "width": 1400.0, "height": 900.0, "x": null, "y": null, "always_on_top": false }
        });
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.json");
        std::fs::write(&path, old_json.to_string()).unwrap();
        let loaded = load_from(&path);
        assert_eq!(loaded.sidebar_width, 220.0);
        assert!(loaded.sidebar_toggle);
    }

    #[test]
    fn old_theme_field_migrates_to_theme_mode() {
        // 旧版配置格式：只有 `theme` 字段（light/dark），
        // 依赖 serde `alias = "theme"` 自动映射到 theme_mode
        let old_json = serde_json::json!({
            "theme": "dark",
            "window": {
                "width": 1400.0,
                "height": 900.0,
                "x": null,
                "y": null,
                "always_on_top": false
            },
            "global_shortcut": "Ctrl+Shift+Space",
            "dashboard_mid_content": "countdown",
            "countdown_sound": false
        })
        .to_string();

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.json");
        fs::write(&path, old_json).unwrap();

        let loaded = load_from(&path);
        assert_eq!(loaded.theme_mode, "dark");
        assert_eq!(loaded.theme_preset, "indigo");
        assert!(loaded.accent_color.is_none());
    }

    // ---------------- 已废弃端点字段的归一迁移 ----------------
    // 守的是「老 app.json 里的 R2/COS 地址没有任何迁移、升级后刷新市场永远 404」那个坑：
    // 0.6.0 已发布后仍在多台机器上复现，界面上又没有任何入口能改回来。
    // v0.6.1 起两个字段本身废弃（地址改为按服务端地址拼），归一迁移保证文件里不再留着
    // 会误导排查的旧地址。

    #[test]
    fn legacy_endpoint_values_are_normalized_and_persisted() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.json");
        let mut cfg = AppConfig::default();
        // R2 时代残留 + COS 时代残留（0.6.0 及更早安装写进 app.json 的默认值）
        cfg.market_endpoint = "https://r2.dckxx.com/extensions/registry.json".to_string();
        cfg.update_endpoint =
            "https://x-hub-dist-1251402600.cos.ap-guangzhou.myqcloud.com/releases/update.json"
                .to_string();
        fs::write(&path, serde_json::to_string_pretty(&cfg).unwrap()).unwrap();

        let loaded = load_from(&path);
        assert_eq!(loaded.market_endpoint, market_registry_url());
        assert_eq!(loaded.update_endpoint, update_manifest_url());

        // 归一必须落盘（否则用户手看 app.json 仍是旧地址，且每次启动都要重写一遍）
        let on_disk = fs::read_to_string(&path).unwrap();
        assert!(on_disk.contains(MARKET_REGISTRY_PATH));
        assert!(on_disk.contains(UPDATE_MANIFEST_PATH));
        assert!(!on_disk.contains("r2.dckxx.com"));
        assert!(!on_disk.contains("cos.ap-guangzhou"));
    }

    #[test]
    fn default_config_gets_canonical_endpoints() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.json");
        fs::write(&path, serde_json::to_string_pretty(&AppConfig::default()).unwrap()).unwrap();

        let loaded = load_from(&path);
        assert_eq!(loaded.market_endpoint, market_registry_url());
        assert_eq!(loaded.update_endpoint, update_manifest_url());
        // 两个地址都必须落在平台服务端域名下，且带 https（http 会 301，POST 语义会丢）
        for url in [market_registry_url(), update_manifest_url()] {
            assert!(url.starts_with("https://"));
            assert!(url.starts_with(DEFAULT_SERVER_URL));
        }
    }

    // ---------------- merge_disk_authoritative 回归测试 ----------------
    // 这一组守的是「后端管理的字段被前端启动快照整份覆盖」那个坑（踩过两次）。
    // 反向也守：用户可编辑项必须仍然以前端提交为准，不能被合并顺手冻住。

    /// 造一份「磁盘上的当前配置」：后端管理的字段全部设成**非默认值**，
    /// 这样「被快照覆盖」一定表现为断言失败，而不是恰好等于默认值蒙混过关。
    fn disk_with_backend_values() -> AppConfig {
        AppConfig {
            chat_models: vec![ChatModelConfig {
                id: "disk-model".to_string(),
                name: "磁盘上的模型".to_string(),
                base_url: "https://example.invalid/v1".to_string(),
                model: "disk-model-v1".to_string(),
                api_key: String::new(),
                is_default: true,
                has_api_key: false,
                supports_vision: false,
                thinking_mode: String::new(),
                extra_body: String::new(),
                context_window_tokens: 0,
                model_type: "chat".into(),
                provider_name: "Disk".to_string(),
            }],
            chat_window_mode: true,
            chat_window_width: 777.0,
            chat_window_height: 666.0,
            chat_window_x: Some(111.0),
            chat_window_y: Some(222.0),
            chat_window_pinned: true,
            floating_ball_enabled: false,
            floating_ball_auto_hide: false,
            floating_ball_with_main: true,
            floating_ball_buttons: vec!["view:disk".to_string()],
            floating_ball_x: Some(333.0),
            floating_ball_y: Some(444.0),
            dev_extensions: vec!["E:\\src\\my-ext".to_string()],
            dev_mode_enabled: true,
            skill_roots: vec!["E:\\skills-custom".to_string()],
            skipped_update_version: "9.9.9".to_string(),
            update_snooze_until_ms: 1_893_456_000_000,
            embedding_provider_name: "磁盘嵌入服务".to_string(),
            embedding_base_url: "https://embed.example.invalid/v1".to_string(),
            embedding_model: "disk-embed".to_string(),
            embedding_dim: Some(1536),
            rerank_provider_name: "磁盘重排服务".to_string(),
            rerank_base_url: "https://rerank.example.invalid/v1".to_string(),
            rerank_model: "disk-rerank".to_string(),
            knowledge_context_enabled: true,
            knowledge_context_model: "disk-context-model".to_string(),
            knowledge_parent_child_enabled: true,
            ..AppConfig::default()
        }
    }

    /// 模拟前端整份提交里「后端字段被冲掉」的那一半：把磁盘配置序列化后**删掉登记的键**
    /// 再反序列化回来 —— 复现「前端不认识这些字段」的路径（如 `skill_roots`）。
    /// 注意另一条路径（前端认识、但带的是启动快照旧值，如 `chat_models`/`floating_ball_*`）
    /// 的形态等价：值不是当前的磁盘值。两条都由下面的断言覆盖。
    /// 补缺用的是 `AppConfig::default()` 的**同名字段值**（容器级 `#[serde(default)]`），
    /// 不是字段类型的 `Default` —— 所以默认模型/默认悬浮球按钮会填进来，而不是空值。
    fn snapshot_without_backend_fields(disk: &AppConfig) -> AppConfig {
        let mut value = serde_json::to_value(disk).unwrap();
        let obj = value.as_object_mut().unwrap();
        for field in BACKEND_MANAGED_FIELDS {
            obj.remove(*field);
        }
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn merge_keeps_backend_managed_fields() {
        let disk = disk_with_backend_values();
        let snapshot = snapshot_without_backend_fields(&disk);

        // 前提校验：快照确实与磁盘不同（否则这个测试什么也没守）
        assert_ne!(
            snapshot.dev_extensions, disk.dev_extensions,
            "快照里的 dev_extensions 应当已被清空，测试前提不成立"
        );
        assert_ne!(
            snapshot.skill_roots, disk.skill_roots,
            "快照里的 skill_roots 应当已被清空，测试前提不成立"
        );
        // 注意：容器级 `#[serde(default)]` 会用 `AppConfig::default()` 的**同名字段值**补缺，
        // 所以缺字段的快照拿到的是默认模型/默认悬浮球按钮，而不是空值 —— 正是旧快照的形状。
        assert_ne!(
            serde_json::to_value(&snapshot.chat_models).unwrap(),
            serde_json::to_value(&disk.chat_models).unwrap()
        );

        let mut merged = snapshot.clone();
        merge_disk_authoritative(&mut merged, &disk);

        // 比对整体 JSON：字段级断言写漏了也逃不掉（JSON 里每个键都要等于磁盘值）
        assert_eq!(
            serde_json::to_value(&merged.chat_models).unwrap(),
            serde_json::to_value(&disk.chat_models).unwrap()
        );
        assert_eq!(merged.chat_window_mode, disk.chat_window_mode);
        assert_eq!(merged.chat_window_width, disk.chat_window_width);
        assert_eq!(merged.chat_window_height, disk.chat_window_height);
        assert_eq!(merged.chat_window_x, disk.chat_window_x);
        assert_eq!(merged.chat_window_y, disk.chat_window_y);
        assert_eq!(merged.chat_window_pinned, disk.chat_window_pinned);
        assert_eq!(merged.floating_ball_enabled, disk.floating_ball_enabled);
        assert_eq!(merged.floating_ball_auto_hide, disk.floating_ball_auto_hide);
        assert_eq!(
            merged.floating_ball_with_main,
            disk.floating_ball_with_main
        );
        assert_eq!(merged.floating_ball_buttons, disk.floating_ball_buttons);
        assert_eq!(merged.floating_ball_x, disk.floating_ball_x);
        assert_eq!(merged.floating_ball_y, disk.floating_ball_y);
        assert_eq!(merged.dev_extensions, disk.dev_extensions);
        assert_eq!(merged.dev_mode_enabled, disk.dev_mode_enabled);
        assert_eq!(merged.skill_roots, disk.skill_roots);
        assert_eq!(merged.skipped_update_version, disk.skipped_update_version);
        assert_eq!(merged.update_snooze_until_ms, disk.update_snooze_until_ms);
    }

    /// 清单漏登就是这条红：任何登记在案的名字都必须是 `AppConfig` 真实存在的字段，
    /// 且合并后确实取到了磁盘值（名字打错/字段改名都能被抓到）。
    #[test]
    fn backend_managed_field_list_is_real_and_effective() {
        let disk = disk_with_backend_values();
        let mut merged = snapshot_without_backend_fields(&disk);
        merge_disk_authoritative(&mut merged, &disk);

        let merged_json = serde_json::to_value(&merged).unwrap();
        let disk_json = serde_json::to_value(&disk).unwrap();
        for field in BACKEND_MANAGED_FIELDS {
            assert!(
                merged_json.get(field).is_some(),
                "BACKEND_MANAGED_FIELDS 里的 `{field}` 不是 AppConfig 的字段（名字写错或字段已改名）"
            );
            assert_eq!(
                merged_json.get(field),
                disk_json.get(field),
                "`{field}` 声明为后端管理，但合并后没有取磁盘值"
            );
        }
    }

    /// 反向：用户可编辑项必须仍以前端提交为准（合并别把手伸过头，把所有设置都冻成磁盘旧值）。
    #[test]
    fn merge_keeps_user_editable_fields_from_snapshot() {
        let disk = AppConfig::default();
        let mut snapshot = snapshot_without_backend_fields(&disk);
        snapshot.theme_mode = "dark".to_string();
        snapshot.theme_preset = "midnight".to_string();
        snapshot.accent_color = Some("#8b8bff".to_string());
        snapshot.sidebar_toggle = true;
        snapshot.window.width = 1280.0;
        snapshot.dashboard_layout = r#"[{"id":"clock"}]"#.to_string();

        let mut merged = snapshot.clone();
        merge_disk_authoritative(&mut merged, &disk);

        assert_eq!(merged.theme_mode, "dark");
        assert_eq!(merged.theme_preset, "midnight");
        assert_eq!(merged.accent_color.as_deref(), Some("#8b8bff"));
        assert!(merged.sidebar_toggle);
        assert_eq!(merged.window.width, 1280.0);
        assert_eq!(merged.dashboard_layout, snapshot.dashboard_layout);
    }

    #[test]
    fn normalize_truncates_dashboard_layout_presets() {
        let mut config = AppConfig::default();
        config.dashboard_layout_presets = (0..(MAX_DASHBOARD_LAYOUT_PRESETS + 2))
            .map(|i| DashboardLayoutPreset {
                name: format!("布局 {i}"),
                layout: "[]".to_string(),
            })
            .collect();

        normalize(&mut config);

        assert_eq!(
            config.dashboard_layout_presets.len(),
            MAX_DASHBOARD_LAYOUT_PRESETS
        );
        assert_eq!(config.dashboard_layout_presets[0].name, "布局 0");
    }
}
