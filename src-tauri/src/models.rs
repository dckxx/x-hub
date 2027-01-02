use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum ResourceKind {
    App,
    Web,
    File,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Resource {
    pub id: i64,
    pub kind: ResourceKind,
    pub name: String,
    pub target: String,
    pub category: Option<String>,
    pub icon: Option<String>,
    pub args: Option<String>,
    pub sort_order: i64,
    pub last_launched_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    /// 所属速达分区 id（「全部」tab 的自定义分组，跨大类）；NULL = 未分区。
    /// 与 category（小类）是两个独立维度：小类归各大类的筛选 chips 用，分区只管「全部」的陈列。
    #[serde(default)]
    pub zone_id: Option<i64>,
    /// 用途说明（非敏感：这个网页/程序/文件是什么），编辑弹窗与卡片悬浮提示展示
    #[serde(default)]
    pub description: Option<String>,
    /// 备注（敏感：可存网页账号密码、文件解压密码等）。DPAPI 加密落盘（secret.rs，
    /// `dp1:` 前缀密文），内存与 IPC 中为明文；扩展桥载荷一律剥离本字段
    #[serde(default)]
    pub remark: Option<String>,
    /// 备注自定义标签（如「账号密码」「解压密码」）；NULL = 默认「备注」
    #[serde(default)]
    pub remark_label: Option<String>,
    /// 命令模式（仅 App，issue #57）：target 是系统命令、args 原样传给命令，
    /// 启动走系统 Shell（不是磁盘上的程序路径）。false = 普通本地程序。
    #[serde(default)]
    pub is_command: bool,
    /// 允许多开（仅 App，issue #64）：true = 普通启动时不走「已运行则调度前台」，
    /// 直接再拉起一次进程（能否真的多开取决于目标应用自身是否支持多实例）。
    /// 默认 false：保留原行为——已运行且有可见窗口时调度前台。
    #[serde(default)]
    pub allow_multi: bool,
}

/// 速达小类（ADR 0012）：大类（resources.kind）下单归属的小类，单归属、非多选标签。
/// 各大类一套小类库，允许同名不同义；存量资源 category 为 NULL =「未归类」。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResourceSubcategory {
    pub id: i64,
    pub kind: String,
    pub name: String,
    pub sort_order: i64,
    pub is_default: bool,
}

/// 速达分区：「全部」tab 的自定义成组陈列（如「办公区」「影音区」），跨大类混居、
/// 无 kind 维度、无层级；成员经 resources.zone_id 关联。一个分区都没有时「全部」保持平铺。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResourceZone {
    pub id: i64,
    pub name: String,
    pub sort_order: i64,
    /// 分区框宽度（卡片格数，吸附单元），新建默认 3
    #[serde(default = "default_zone_cols")]
    pub cols: i64,
    /// 分区框高度（卡片行数，固定可见窗口——内容超出在分区内滚轮滚动，不再自动膨胀），新建默认 2
    #[serde(default = "default_zone_rows")]
    pub rows: i64,
    /// 分区内卡片/图标的缩放覆盖（null = 跟随全局 suda_icon_scale）。
    /// issue #37：各分区应用数量差别大，密度需求不同，允许分区级覆盖全局档位
    #[serde(default)]
    pub scale: Option<f64>,
}

fn default_zone_cols() -> i64 {
    3
}

fn default_zone_rows() -> i64 {
    2
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Note {
    pub id: i64,
    pub title: String,
    pub content: String,
    pub created_at: String,
    pub updated_at: String,
    /// 所在文件夹（NULL = 树根）；速记改造（docs/speednote-plan.md）新增
    #[serde(default)]
    pub folder_id: Option<i64>,
    /// 剪藏来源 URL（普通笔记为空串）；同 URL 落库即去重键
    #[serde(default)]
    pub source_url: String,
    /// 回收站标记（NULL = 正常；有值 = 已移入回收站）
    #[serde(default)]
    pub deleted_at: Option<String>,
    /// 自定义树图标（emoji，用户设置；None = 默认文件图标）
    #[serde(default)]
    pub icon: Option<String>,
    /// 组内手动排序位（拖拽排序；None = 未手动排序）
    #[serde(default)]
    pub sort_order: Option<i64>,
    /// 笔记形态：text = 文本笔记（Markdown 正文）；sheet = 表格笔记（content 存 xhub-sheet
    /// 协议 URL，文件本体在数据根 notes/files/，由表格编辑器读写）
    #[serde(default = "default_note_kind")]
    pub kind: String,
}

fn default_note_kind() -> String {
    "text".to_string()
}

/// 笔记文件夹（单归属、可嵌套；builtin=1 的「剪藏」不可改名/删除，ADR 0015）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NoteFolder {
    pub id: i64,
    pub name: String,
    pub parent_id: Option<i64>,
    pub sort_order: i64,
    pub builtin: bool,
    pub created_at: String,
}

/// 回收站保留策略下的清理报告（purge_expired_notes）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PurgeReport {
    pub purged: usize,
}

/// 双链出链项（to_note_id = None 表示「未链接提及」，引用了不存在的标题）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NoteLinkOut {
    pub to_title: String,
    pub to_note_id: Option<i64>,
}

/// 双链入链项（谁引用了我）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NoteLinkIn {
    pub from_note_id: i64,
    pub from_title: String,
}

/// 反链面板数据（get_note_links）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NoteLinks {
    pub outgoing: Vec<NoteLinkOut>,
    pub incoming: Vec<NoteLinkIn>,
}

/// 孤儿文件清理报告（先 dry_run 出报告，用户确认后再真删；覆盖 notes/images + notes/files）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NoteImageGcReport {
    pub dry_run: bool,
    /// 笔记附件文件总数（图片 + 表格文档）
    pub total_files: usize,
    /// 被活笔记（含回收站）引用的附件数
    pub referenced: usize,
    /// 孤儿文件名列表（hash.ext）
    pub orphan_files: Vec<String>,
    /// 真删模式下的实际删除数（dry_run = 0）
    pub removed: usize,
    /// 删除失败的文件数（被占用等）
    pub failed: usize,
}

/// 导入笔记表格文档的结果（速记内嵌 Excel 卡片用）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportedNoteSheet {
    /// 展示名（用户导入时的文件名，仅用于卡片文案）
    pub name: String,
    /// 可内嵌 Markdown 的 xhub-sheet 协议 URL
    pub url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchResult {
    pub resources: Vec<Resource>,
    pub notes: Vec<Note>,
    pub todos: Vec<Todo>,
    /// 提示词（全局搜索扩展域：命中后一键复制）
    pub snippets: Vec<Snippet>,
    /// 剪贴板历史（全局搜索扩展域：命中后写回系统剪贴板）
    pub clipboard: Vec<ClipboardItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Todo {
    pub id: i64,
    pub title: String,
    pub done: bool,
    /// 旧三态优先级（0 普通 / 1 重要 / 2 紧急）。v0.9.14 已退役：UI 只读写 quadrant，
    /// 字段仅为载荷兼容保留，不再被任何界面修改
    pub priority: i64,
    /// 四象限归置：1=重要紧急 / 2=重要不紧急 / 3=不重要紧急 / 4=不重要不紧急
    #[serde(default = "default_quadrant")]
    pub quadrant: i64,
    pub created_at: String,
    pub updated_at: String,
    pub completed_at: Option<String>,
    /// 截止时刻（毫秒时间戳）；无截止为 NULL
    #[serde(default)]
    pub due_at: Option<i64>,
    /// 提醒时刻（毫秒时间戳）；可独立于截止时间设置
    #[serde(default)]
    pub remind_at: Option<i64>,
    /// 提醒是否已触发（到点发过通知即置 1，防后台线程每秒重复提醒）
    #[serde(default)]
    pub remind_fired: bool,
    /// 提醒通知方式：both=弹窗+声音 / popup=仅弹窗 / sound=仅声音 / none=静默。
    /// ''（老数据默认）按 popup 处理 = 历史行为零变化；归一见 repo::todo::normalize_notify_mode
    #[serde(default)]
    pub remind_notify_mode: String,
    /// 父待办 id（子待办缩进挂在父条目下；顶级为 NULL）
    #[serde(default)]
    pub parent_id: Option<i64>,
    /// 手动拖拽排序位（分组内按此升序）；NULL = 未手动排序，按创建时间倒序
    #[serde(default)]
    pub sort_order: Option<i64>,
    /// 乐观锁版本号（局域网同步冲突检测；写回时需携带期望 version，命中后 +1）
    #[serde(default)]
    pub version: i64,
    /// 轻量 Markdown 正文（勾选一律用子待办）
    #[serde(default)]
    pub description: String,
    /// 置顶：脱离日期分组，固定排在列表最顶部「置顶」区
    #[serde(default)]
    pub pinned: bool,
    /// 周期规则总开关：once / daily / weekly / monthly / yearly / weekdays / custom
    #[serde(default = "default_repeat_mode")]
    pub repeat_mode: String,
    /// custom：每 N 个 repeat_unit
    #[serde(default)]
    pub repeat_every: Option<i64>,
    /// custom：day / week / month / year
    #[serde(default)]
    pub repeat_unit: Option<String>,
    /// 位掩码 bit0=周一 … bit6=周日
    #[serde(default)]
    pub repeat_weekdays: Option<i64>,
    /// monthly：1..31，-1 = 月末
    #[serde(default)]
    pub repeat_month_day: Option<i64>,
    /// monthly：第几个（1..5，-1 = 最后一个）
    #[serde(default)]
    pub repeat_month_nth: Option<i64>,
    /// 结束条件：never / until / count
    #[serde(default)]
    pub repeat_end_mode: Option<String>,
    /// until：截止日期（毫秒时间戳）
    #[serde(default)]
    pub repeat_end_at: Option<i64>,
    /// count：共 N 次
    #[serde(default)]
    pub repeat_count: Option<i64>,
    /// 累计完成次数（统计用，不逐次留历史）
    #[serde(default)]
    pub repeat_done_count: i64,
    /// 上次完成时间
    #[serde(default)]
    pub repeat_last_done_at: Option<String>,
}

fn default_repeat_mode() -> String {
    "once".to_string()
}

fn default_quadrant() -> i64 {
    4
}

/// 待办标签（定义表；与笔记标签 tags 无关，两套独立定义）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TodoTag {
    pub id: i64,
    pub name: String,
    /// '' = 用默认色；否则 #rrggbb
    pub color: String,
    pub sort_order: i64,
    pub created_at: String,
}

/// 周期待办在给定区间内的虚拟实例（日历渲染用；不落库）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TodoOccurrence {
    pub todo_id: i64,
    /// 实例时刻（毫秒时间戳）
    pub at_ms: i64,
}

/// 待办-标签关联对（前端构建筛选映射用）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TodoTagLink {
    pub todo_id: i64,
    pub tag_id: i64,
}

/// 待办附件：image = 已收编复制的图片（stored_name = 桶内哈希文件名，正文在
/// `<数据根>/todos/attachments/<todoId>/`）；file = 原始路径引用（src_path，不复制副本）。
/// exists 为列表现查的「源文件是否还在」（引用文件被移动/删除后 false = 失效态）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TodoAttachment {
    pub id: i64,
    pub todo_id: i64,
    /// 'image' | 'file'
    pub kind: String,
    #[serde(default)]
    pub stored_name: String,
    #[serde(default)]
    pub src_path: String,
    pub file_name: String,
    #[serde(default)]
    pub mime: String,
    #[serde(default)]
    pub size: i64,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub exists: bool,
    /// 供前端 convertFileSrc 渲染的绝对路径：image = 桶内文件；file = 原路径（同 src_path）
    #[serde(default)]
    pub abs_path: String,
}

/// 删除撤销恢复用的附件快照输入（不含 id / exists，由恢复侧重建）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TodoAttachmentInput {
    pub kind: String,
    #[serde(default)]
    pub stored_name: String,
    #[serde(default)]
    pub src_path: String,
    pub file_name: String,
    #[serde(default)]
    pub mime: String,
    #[serde(default)]
    pub size: i64,
}

/// 周期规则（`repeat_mode = once` 之外才有效）。
/// 与倒计时 countdowns 的做法一致：用有约束的列表达，不用自由文本（RRULE 只作导入导出格式）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepeatRule {
    /// once / daily / weekly / monthly / yearly / weekdays / custom
    pub mode: String,
    pub every: Option<i64>,
    /// day / week / month / year
    pub unit: Option<String>,
    pub weekdays: Option<i64>,
    pub month_day: Option<i64>,
    pub month_nth: Option<i64>,
    /// never / until / count
    pub end_mode: Option<String>,
    pub end_at: Option<i64>,
    pub count: Option<i64>,
}

impl RepeatRule {
    pub fn from_todo(t: &Todo) -> Self {
        Self {
            mode: t.repeat_mode.clone(),
            every: t.repeat_every,
            unit: t.repeat_unit.clone(),
            weekdays: t.repeat_weekdays,
            month_day: t.repeat_month_day,
            month_nth: t.repeat_month_nth,
            end_mode: t.repeat_end_mode.clone(),
            end_at: t.repeat_end_at,
            count: t.repeat_count,
        }
    }

    pub fn is_once(&self) -> bool {
        self.mode == "once"
    }

    /// 只保留当前 mode 用得上的列（与 countdowns.interval_minutes 仅 interval 模式有值同理），
    /// 避免改模式后残留旧列被后续读取误判。
    pub fn normalize(&mut self) {
        let keep_every = self.mode == "custom";
        let keep_unit = self.mode == "custom";
        let keep_weekdays = self.mode == "weekly"
            || (self.mode == "custom" && self.unit.as_deref() == Some("week"))
            || (self.mode == "monthly" && self.month_nth.is_some());
        let keep_month_day = self.mode == "monthly" && self.month_nth.is_none();
        let keep_month_nth = self.mode == "monthly" && self.month_nth.is_some();
        if !keep_every {
            self.every = None;
        }
        if !keep_unit {
            self.unit = None;
        }
        if !keep_weekdays {
            self.weekdays = None;
        }
        if !keep_month_day {
            self.month_day = None;
        }
        if !keep_month_nth {
            self.month_nth = None;
        }
        if self.mode == "once" {
            self.end_mode = None;
            self.end_at = None;
            self.count = None;
        }
    }

    /// 校验（宿主命令与扩展桥共用）：非法取值 fail-fast，避免静默降级成别的周期。
    pub fn validate(&self) -> Result<(), String> {
        const MODES: [&str; 7] = ["once", "daily", "weekly", "monthly", "yearly", "weekdays", "custom"];
        if !MODES.contains(&self.mode.as_str()) {
            return Err(format!("INVALID_ARGUMENT: repeat.mode 取值非法: {}", self.mode));
        }
        if let Some(unit) = self.unit.as_deref() {
            if !["day", "week", "month", "year"].contains(&unit) {
                return Err(format!("INVALID_ARGUMENT: repeat.unit 取值非法: {unit}"));
            }
        }
        if let Some(end_mode) = self.end_mode.as_deref() {
            if !["never", "until", "count"].contains(&end_mode) {
                return Err(format!("INVALID_ARGUMENT: repeat.endMode 取值非法: {end_mode}"));
            }
            if end_mode == "until" && self.end_at.is_none() {
                return Err("INVALID_ARGUMENT: endMode=until 需要 endAt".to_string());
            }
            if end_mode == "count" && self.count.unwrap_or(0) <= 0 {
                return Err("INVALID_ARGUMENT: endMode=count 需要 count > 0".to_string());
            }
        }
        // 数值列范围校验。扩展是不可信输入源，而非法值在引擎里会静默改变语义：
        // monthNth=0 算不出锚点 → 规则被当成「已用尽」→ 周期静默转一次性；
        // weekdays 越界（如 1<<40）会被 weekday_from_index 兜底成周日。
        // every 上限同时防 chrono 的 Duration::days 溢出 panic（极大间隔的 custom）。
        if let Some(day) = self.month_day {
            if day != -1 && !(1..=31).contains(&day) {
                return Err(format!(
                    "INVALID_ARGUMENT: repeat.monthDay 取值非法: {day}（1..31 或 -1）"
                ));
            }
        }
        if let Some(nth) = self.month_nth {
            if nth != -1 && !(1..=5).contains(&nth) {
                return Err(format!(
                    "INVALID_ARGUMENT: repeat.monthNth 取值非法: {nth}（1..5 或 -1）"
                ));
            }
        }
        if let Some(mask) = self.weekdays {
            if !(1..=0b111_1111).contains(&mask) {
                return Err(format!(
                    "INVALID_ARGUMENT: repeat.weekdays 位掩码非法: {mask}（bit0=周一 … bit6=周日）"
                ));
            }
        }
        if let Some(every) = self.every {
            if !(1..=999).contains(&every) {
                return Err(format!(
                    "INVALID_ARGUMENT: repeat.every 取值非法: {every}（1..999）"
                ));
            }
        }
        if self.mode == "custom" {
            if self.every.unwrap_or(0) <= 0 {
                return Err("INVALID_ARGUMENT: custom 需要 every > 0".to_string());
            }
            let unit = self.unit.as_deref().unwrap_or("day");
            if unit == "week" && self.weekdays.unwrap_or(0) == 0 {
                return Err("INVALID_ARGUMENT: custom+week 需要选择星期几".to_string());
            }
        }
        if self.mode == "weekly" && self.weekdays.unwrap_or(0) == 0 {
            return Err("INVALID_ARGUMENT: weekly 需要选择星期几".to_string());
        }
        if self.mode == "monthly" {
            if self.month_day.is_none() && self.month_nth.is_none() {
                return Err(
                    "INVALID_ARGUMENT: monthly 需要指定每月第几天或第几个星期几".to_string()
                );
            }
            // 「第几个星期几」必须带掩码，否则 month_anchor 取不到星期几 → 规则静默用尽
            if self.month_nth.is_some() && self.weekdays.unwrap_or(0) == 0 {
                return Err(
                    "INVALID_ARGUMENT: monthly 的「第几个星期几」需要 weekdays".to_string()
                );
            }
        }
        Ok(())
    }
}

/// 便签（工作台左上，slot 1/2 两张卡，每卡一条多行文本）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Sticky {
    pub id: i64,
    pub slot: i64,
    pub content: String,
    /// 乐观锁版本号
    #[serde(default)]
    pub version: i64,
    pub created_at: String,
    pub updated_at: String,
}

/// 脱离为系统级浮窗的便签（slot 对应来源卡片，一卡最多一个浮窗）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DetachedSticky {
    pub id: i64,
    pub slot: i64,
    pub content: String,
    /// 乐观锁版本号
    #[serde(default)]
    pub version: i64,
    pub x: Option<f64>,
    pub y: Option<f64>,
    pub always_on_top: bool,
    pub created_at: String,
    pub updated_at: String,
}

/// 提示词百宝箱单条（可置顶、统计复制次数）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Snippet {
    pub id: i64,
    pub title: String,
    pub content: String,
    /// 类型标签名列表（轻量自由词，与笔记/待办那两套标签体系无关）。
    /// 落库为逗号分隔串，这里拆成数组给前端直接用
    #[serde(default)]
    pub tags: Vec<String>,
    pub is_pinned: bool,
    pub copy_count: i64,
    pub last_copied_at: String,
    pub created_at: String,
    pub updated_at: String,
}

/// 剪贴板历史单条（文本 / 图片 / 文件三类型；html 为可选富文本片段，粘贴时优先还原格式）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClipboardItem {
    pub id: i64,
    pub content: String,
    /// 富文本 HTML 片段（如浏览器复制时携带）；无则空
    pub html: Option<String>,
    /// 来源应用（记录时取前台窗口所属进程名）
    pub source_app: Option<String>,
    pub is_pinned: bool,
    /// 条目类型：text / image / file
    pub kind: String,
    /// 图片快照文件路径（kind=image 时非空，位于 app_data_dir/clipboard/images/）
    pub image_path: Option<String>,
    /// 文件路径列表（kind=file 时非空）
    pub file_paths: Vec<String>,
    pub created_at: String,
    pub updated_at: String,
}

/// 剪贴板历史列表项（浮层列表 / 滚动分页专用，2026-12-15 列表瘦身）：
/// 与 `ClipboardItem` 的区别——**不带 html、content 只是前 `PREVIEW_LEN` 字符的预览**。
/// 列表 UI 单行省略只看得到前几十字符，html 在列表里完全用不到（粘贴/复制走
/// `clipboard_paste` / `clipboard_copy` 按 id 重新取整条）；此前每页 50 条把全量
/// content（≤20000 字符）+ html（≤64 KiB）经 IPC 整体搬运，极端一页可达数 MB。
/// 需要全文的动作（存为速记 / 加入提示词库）走 `clipboard_get(id)` 单独取整条。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClipboardListItem {
    pub id: i64,
    /// 前 `repo::clipboard::PREVIEW_LEN` 字符的预览，**不是全文**
    pub content: String,
    pub source_app: Option<String>,
    pub is_pinned: bool,
    /// 条目类型：text / image / file
    pub kind: String,
    /// 图片快照文件路径（kind=image 时非空，位于 app_data_dir/clipboard/images/）
    pub image_path: Option<String>,
    /// 文件路径列表（kind=file 时非空）
    pub file_paths: Vec<String>,
    pub created_at: String,
    pub updated_at: String,
}

/// 笔记标签（builtin=1 的「剪藏」标签不可改名/删除）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Tag {
    pub id: i64,
    pub name: String,
    pub created_at: String,
    #[serde(default)]
    pub builtin: bool,
}

/// 倒计时（三种形态统一建模）：
/// - once    一次性：end_at 为绝对时刻，到点置 finished，卡片灰态待删
/// - daily   每天固定时刻：end_at 为当天/次日 HH:MM 时刻，到点顺延 24h
/// - interval 每隔 N 分钟：end_at 为当前轮结束时刻，到点按 interval_minutes 顺延
/// total_ms 为周期总长（once 创建时长 / daily 24h / interval N 分钟），用于水位进度。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Countdown {
    pub id: i64,
    pub name: String,
    pub repeat_mode: String,
    pub end_at: i64,
    pub total_ms: i64,
    pub interval_minutes: Option<i64>,
    pub paused: bool,
    pub paused_remaining_ms: Option<i64>,
    pub finished: bool,
    pub floated: bool,
    pub float_x: Option<f64>,
    pub float_y: Option<f64>,
    pub created_at: String,
    pub updated_at: String,
}

/// AI 助手工作区（ADR 0018）：一个用户指定的目录 + 归属于它的会话。会话创建时固定归属、不可移动；
/// 默认工作区常驻不可删，删除其它工作区时会话归入它
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Workspace {
    pub id: i64,
    pub name: String,
    /// canonicalize 后的绝对路径
    pub path: String,
    pub is_default: bool,
    /// 目录当前是否存在：命令层现查填充，repo 层读出时恒 true（不是持久字段，别拿它做判断）
    #[serde(default = "default_true")]
    pub dir_exists: bool,
    /// 工作区记忆笔记（2027-01-01，跨会话共享的项目级事实）在速记「AI 记忆」文件夹里的笔记 id；0 = 尚无
    #[serde(default)]
    pub memory_note_id: i64,
    pub created_at: String,
    pub updated_at: String,
}

fn default_true() -> bool {
    true
}

fn default_chat_kind() -> String {
    "chat".into()
}

fn default_model_type() -> String {
    // 空 = 旧数据 / 未显式分类（按聊天模型对待）；get_chat_models 首次读取时按名称自动分类并落盘。
    // 显式的 "chat" 表示用户确认过的聊天模型，不再被自动分类覆盖。
    String::new()
}

/// AI 对话会话
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatSession {
    pub id: i64,
    pub title: String,
    /// 所属工作区（ADR 0018）：创建时固定；0 仅出现在迁移前的老数据里，迁移会回填为默认工作区
    #[serde(default)]
    pub workspace_id: i64,
    /// 会话选中的模型键：平台入口名（`chat::PLATFORM_ENTRY_NAME`）或自备模型**条目 id**
    /// （老会话存的是模型名，`commands::pick_chat_model` 按 id → name 顺序解析）
    pub model_name: String,
    pub created_at: String,
    pub updated_at: String,
    /// 会话级累计 token（输入 / 输出 / 缓存读取 / 推理）
    #[serde(default)]
    pub tokens_input: i64,
    #[serde(default)]
    pub tokens_output: i64,
    #[serde(default)]
    pub tokens_cache_read: i64,
    #[serde(default)]
    pub tokens_reasoning: i64,
    /// 会话级累计生成耗时（毫秒），用于计算 TPS
    #[serde(default)]
    pub elapsed_ms: i64,
    /// 知识库问答范围 JSON：NULL = 普通对话；{"kind":"all"} /
    /// {"kind":"collection","id":N} / {"kind":"document","id":N} = 开 + 范围
    #[serde(default)]
    pub kb_scope: Option<String>,
    /// 会话类型：'chat' = 普通对话（绑定工作区）；'kb' = 知识库问答专用会话（不注入工作区上下文）
    #[serde(default = "default_chat_kind")]
    pub kind: String,
    /// 会话级推理等级：'' = 跟随模型配置；'off' / 'low' / 'medium' / 'high' = 覆盖模型思考模式
    #[serde(default)]
    pub thinking_mode: String,
    /// 最近一次模型调用的输入 token 数（含缓存；0 = 尚无）——上下文比例 = 它 / 模型窗口
    #[serde(default)]
    pub last_input_tokens: i64,
    /// 最近一次请求中工具占用的上下文（估算 tokens：工具定义 schema + 历史工具调用与结果）
    #[serde(default)]
    pub last_tool_context_tokens: i64,
    /// 长会话压缩（2026-12-30）：更早 turn 的结构化摘要（空 = 未压缩过）。注入模型上下文头部
    /// 供其「回忆」，界面渲染为可展开的分隔卡片；历史消息完整保留在 chat_messages
    #[serde(default)]
    pub compacted_summary: String,
    /// 已被摘要覆盖到的消息边界：id ≤ 它的消息不再进模型上下文（0 = 无）
    #[serde(default)]
    pub compacted_before_msg_id: i64,
    /// 会话记忆笔记（2027-01-01）在速记「AI 记忆」文件夹里的笔记 id；0 = 尚无。注入与界面展示以笔记当前
    /// 内容为准（`get_session` 读出时覆盖 `compacted_summary`），`compacted_summary` 列只是笔记被删后的降级副本
    #[serde(default)]
    pub memory_note_id: i64,
}

/// AI 对话消息（user / assistant / tool；tool 行携带 tool_call_id / tool_name / tool_status）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    pub id: i64,
    pub session_id: i64,
    /// 一次用户输入 = 一个 turn（时间线分组 / 上下文截断 / 服务端计费共用键，计划 §6）
    #[serde(default)]
    pub turn_id: Option<String>,
    pub role: String,
    pub content: String,
    /// assistant 消息携带的工具调用请求（JSON 数组文本）
    #[serde(default)]
    pub tool_calls: Option<String>,
    /// tool 消息对应的调用 id
    #[serde(default)]
    pub tool_call_id: Option<String>,
    /// tool 消息的工具名（UI 与统计用）
    #[serde(default)]
    pub tool_name: Option<String>,
    /// tool 结果状态：ok / error / denied
    #[serde(default)]
    pub tool_status: Option<String>,
    /// 隐藏消息（ADR 0018 缓存优化）：进模型上下文但界面不显示——每回合落一条时间 reminder
    #[serde(default)]
    pub hidden: bool,
    /// 附件（ADR 0018）：JSON 数组文本 `[ChatAttachment]`（空串 = 无）。图片走 image_url 内联，文本拼进正文
    #[serde(default)]
    pub attachments: String,
    /// 结构化附加数据（JSON；目前只有 tool 消息用）：写删工具的 `FileChange`——重开会话时按 turn
    /// 还原「已编辑 N 个文件」产物卡片。不进模型上下文（wire_msg 不带它）。
    #[serde(default)]
    pub meta: Option<String>,
    /// 推理模型的思维链（assistant 消息；界面渲染为「思考过程」折叠块）。不进模型上下文、不回传
    #[serde(default)]
    pub reasoning: Option<String>,
    pub created_at: String,
}

/// 对话附件（ADR 0018）：文件已复制到 `<数据根>/chat-attachments/<session_id>/`，path 是落盘绝对路径
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatAttachment {
    pub name: String,
    /// image（png / jpg / jpeg / webp / gif）或 text
    pub kind: String,
    pub size: i64,
    pub path: String,
}

/// 自定义模型配置（不绑定厂商，统一 OpenAI 兼容协议）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatModelConfig {
    pub id: String,
    pub name: String,
    pub base_url: String,
    pub model: String,
    /// 仅保存时携带；读取/落盘时一律清空（真实 Key 存系统钥匙串）
    pub api_key: String,
    pub is_default: bool,
    /// 是否已配置 API Key（返回给前端做状态展示，保存时忽略）
    #[serde(default)]
    pub has_api_key: bool,
    /// 供应商名称（如 DeepSeek / OpenAI），同一 base_url 下的模型归为一组
    #[serde(default)]
    pub provider_name: String,
    /// 支持图片输入（ADR 0018）：识图模型由用户在设置里手动勾选（服务端清单暂无能力字段）。
    /// 未开启的模型发图片附件会被拦下提示，不静默降级
    #[serde(default)]
    pub supports_vision: bool,
    /// 思考模式：''（默认，不传推理参数）；'off'（关闭）；'low' / 'medium' / 'high'（推理强度）
    #[serde(default)]
    pub thinking_mode: String,
    /// 附加请求体 JSON（高级项）：对象字符串，合并进 /chat/completions 请求体（核心字段不可覆盖）
    #[serde(default)]
    pub extra_body: String,
    /// 模型上下文窗口（tokens）：0 = 未填（压缩阈值用全局字符阈值）；>0 时按窗口自动换算压缩阈值
    #[serde(default)]
    pub context_window_tokens: u32,
    /// 模型类型：chat（默认，聊天用）/ embedding（向量模型）/ rerank（重排模型）
    #[serde(default = "default_model_type")]
    pub model_type: String,
}
