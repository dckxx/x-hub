use rusqlite::{Connection, Result};
use std::path::Path;

pub fn init(path: &Path) -> Result<Connection> {
    let conn = Connection::open(path)?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    // 云同步墓碑依赖级联删除也触发 DELETE 触发器（删父待办时子待办要留墓碑）：
    // SQLite 默认 recursive_triggers=OFF，级联动作不触发触发器，必须显式打开。
    conn.pragma_update(None, "recursive_triggers", "ON")?;
    migrate(&conn)?;
    Ok(conn)
}

#[cfg(test)]
pub fn init_in_memory() -> Result<Connection> {
    let conn = Connection::open_in_memory()?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    conn.pragma_update(None, "recursive_triggers", "ON")?;
    migrate(&conn)?;
    Ok(conn)
}

/// Agent 工具执行用短连接（#t44）：主连接被 DbState 互斥锁保护，而 agent 循环跨 await，
/// 不能持锁执行工具。WAL 模式下多连接读写安全；工具执行频率远低于模型调用，
/// 每次调用开一条短连接（本地文件，成本可忽略）换取零锁竞争。
pub fn open_tool_connection() -> Result<Connection> {
    let path = crate::paths::data_root().join("app.db");
    let conn = Connection::open(path)?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    Ok(conn)
}

fn table_exists(conn: &Connection, name: &str) -> bool {
    conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
        rusqlite::params![name],
        |row| row.get::<_, i64>(0),
    )
    .map(|n| n > 0)
    .unwrap_or(false)
}

/// 存量待办的四象限一次性回填启发式（设计访谈 Q9-A 定案）：
/// 重要 = priority ∈ {1(重要), 2(紧急)}；紧急 = 有截止且 ≤3 天或已逾期。
/// 组合落位：重要×紧急 → 1 / 重要×不紧急 → 2 / 不重要×紧急 → 3 / 不重要×不紧急 → 4。
/// 只在补列那一刻回填一次，之后永不自动重算，归置只随用户拖拽/圆点点击改写。
fn backfill_quadrant(priority: i64, due_at: Option<i64>, now_ms: i64) -> i64 {
    let important = (1..=2).contains(&priority);
    let urgent = matches!(due_at, Some(d) if d <= now_ms + 3 * 24 * 60 * 60 * 1000);
    match (important, urgent) {
        (true, true) => 1,
        (true, false) => 2,
        (false, true) => 3,
        (false, false) => 4,
    }
}

fn migrate(conn: &Connection) -> Result<()> {
    // 全新安装：直接建合一的 resources 表（kind 含 app/web/file，不再有分组）
    conn.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS resources (
          id INTEGER PRIMARY KEY AUTOINCREMENT,
          kind TEXT NOT NULL CHECK (kind IN ('app', 'web', 'file')),
          name TEXT NOT NULL,
          target TEXT NOT NULL,
          category TEXT,
          icon TEXT,
          args TEXT,
          is_command INTEGER NOT NULL DEFAULT 0,
          allow_multi INTEGER NOT NULL DEFAULT 0,
          description TEXT,
          remark TEXT,
          remark_label TEXT,
          sort_order INTEGER NOT NULL DEFAULT 0,
          last_launched_at TEXT,
          created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now')),
          updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now'))
        );

        CREATE TABLE IF NOT EXISTS notes (
          id INTEGER PRIMARY KEY AUTOINCREMENT,
          title TEXT NOT NULL DEFAULT '',
          content TEXT NOT NULL DEFAULT '',
          created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now')),
          updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now')),
          sort_order INTEGER
        );

        CREATE TABLE IF NOT EXISTS tags (
          id INTEGER PRIMARY KEY AUTOINCREMENT,
          name TEXT NOT NULL UNIQUE,
          created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now'))
        );

        CREATE TABLE IF NOT EXISTS note_tags (
          note_id INTEGER NOT NULL REFERENCES notes(id) ON DELETE CASCADE,
          tag_id INTEGER NOT NULL REFERENCES tags(id) ON DELETE CASCADE,
          PRIMARY KEY (note_id, tag_id)
        );

        CREATE TABLE IF NOT EXISTS todos (
          id INTEGER PRIMARY KEY AUTOINCREMENT,
          title TEXT NOT NULL,
          done INTEGER NOT NULL DEFAULT 0,
          priority INTEGER NOT NULL DEFAULT 0,
          -- 四象限归置（1=重要紧急 / 2=重要不紧急 / 3=不重要紧急 / 4=不重要不紧急）。
          -- v0.9.14 起 priority 退役：UI 只读写 quadrant，priority 列仅为兼容保留
          quadrant INTEGER NOT NULL DEFAULT 4,
          -- 截止 / 提醒时刻（毫秒时间戳，均可空）；remind_fired 防重复提醒
          due_at INTEGER,
          remind_at INTEGER,
          remind_fired INTEGER NOT NULL DEFAULT 0,
          -- 子待办父级（删除父条目时经外键级联删除子条目）
          parent_id INTEGER REFERENCES todos(id) ON DELETE CASCADE,
          -- 手动拖拽排序位（分组内升序；NULL = 未手动排序，组内按创建时间倒序）
          sort_order INTEGER,
          -- 乐观锁版本号（局域网同步冲突检测：每次写回 +1）
          version INTEGER NOT NULL DEFAULT 0,
          created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now')),
          updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now')),
          completed_at TEXT,
          -- 轻量 Markdown 正文（勾选一律用子待办，正文不放 checklist）
          description TEXT NOT NULL DEFAULT '',
          -- 置顶：脱离日期分组，固定排在列表最顶部「置顶」区
          pinned INTEGER NOT NULL DEFAULT 0,
          -- 周期规则总开关：once 一次性 / daily / weekly / monthly / yearly / weekdays / custom
          repeat_mode TEXT NOT NULL DEFAULT 'once',
          -- custom：每 N 个 repeat_unit
          repeat_every INTEGER,
          repeat_unit TEXT,
          -- 位掩码 bit0=周一 … bit6=周日（weekly 多选、custom+week 用）
          repeat_weekdays INTEGER,
          -- monthly：1..31，-1 = 月末
          repeat_month_day INTEGER,
          -- monthly：第几个（1..5，-1 = 最后一个），非空时与 repeat_weekdays 组合表达「第几个星期几」
          repeat_month_nth INTEGER,
          -- 结束条件：never / until / count
          repeat_end_mode TEXT,
          repeat_end_at INTEGER,
          repeat_count INTEGER,
          -- 累计完成次数与上次完成时间（统计用，不逐次留历史）
          repeat_done_count INTEGER NOT NULL DEFAULT 0,
          repeat_last_done_at TEXT
        );

        -- 待办标签：与笔记标签（tags / note_tags）是两套独立定义，互不同步
        CREATE TABLE IF NOT EXISTS todo_tags (
          id INTEGER PRIMARY KEY AUTOINCREMENT,
          name TEXT NOT NULL UNIQUE,
          -- '' = 用默认色；否则 #rrggbb
          color TEXT NOT NULL DEFAULT '',
          sort_order INTEGER NOT NULL DEFAULT 0,
          created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now'))
        );

        CREATE TABLE IF NOT EXISTS todo_tag_links (
          todo_id INTEGER NOT NULL REFERENCES todos(id) ON DELETE CASCADE,
          tag_id INTEGER NOT NULL REFERENCES todo_tags(id) ON DELETE CASCADE,
          PRIMARY KEY (todo_id, tag_id)
        );

        -- 待办附件：image = 已收编复制的图片（stored_name = 桶内内容哈希文件名）；
        -- file = 原始路径引用（src_path = 原文件绝对路径，不复制副本，失效只标记不删除）。
        -- 图片文件按待办分桶存 <数据根>/todos/attachments/<todoId>/，删除待办时整目录
        -- 移入 .trash（撤销可恢复），应用启动时清空 .trash（见 todo_attachments.rs）。
        -- 一期不参与云同步（文件体走不了 DB 通道）。
        CREATE TABLE IF NOT EXISTS todo_attachments (
          id INTEGER PRIMARY KEY AUTOINCREMENT,
          todo_id INTEGER NOT NULL REFERENCES todos(id) ON DELETE CASCADE,
          kind TEXT NOT NULL CHECK (kind IN ('image', 'file')),
          -- image：桶内文件名（<16位hex哈希>.<ext>）；file 为空串
          stored_name TEXT NOT NULL DEFAULT '',
          -- file：原始文件绝对路径；image 为空串
          src_path TEXT NOT NULL DEFAULT '',
          file_name TEXT NOT NULL,
          mime TEXT NOT NULL DEFAULT '',
          size INTEGER NOT NULL DEFAULT 0,
          created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now'))
        );
        CREATE INDEX IF NOT EXISTS idx_todo_attachments_todo ON todo_attachments(todo_id);

        CREATE TABLE IF NOT EXISTS stickies (
          id INTEGER PRIMARY KEY AUTOINCREMENT,
          slot INTEGER NOT NULL UNIQUE CHECK (slot IN (1, 2)),
          content TEXT NOT NULL DEFAULT '',
          -- 乐观锁版本号
          version INTEGER NOT NULL DEFAULT 0,
          created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now')),
          updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now'))
        );

        CREATE TABLE IF NOT EXISTS detached_stickies (
          id INTEGER PRIMARY KEY AUTOINCREMENT,
          slot INTEGER NOT NULL UNIQUE CHECK (slot IN (1, 2)),
          content TEXT NOT NULL DEFAULT '',
          x REAL,
          y REAL,
          always_on_top INTEGER NOT NULL DEFAULT 1,
          -- 乐观锁版本号
          version INTEGER NOT NULL DEFAULT 0,
          created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now')),
          updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now'))
        );

        CREATE TABLE IF NOT EXISTS snippets (
          id INTEGER PRIMARY KEY AUTOINCREMENT,
          title TEXT NOT NULL,
          content TEXT NOT NULL,
          is_pinned INTEGER NOT NULL DEFAULT 0,
          copy_count INTEGER NOT NULL DEFAULT 0,
          last_copied_at TEXT NOT NULL DEFAULT '',
          created_at TEXT NOT NULL,
          updated_at TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS countdowns (
          id INTEGER PRIMARY KEY AUTOINCREMENT,
          name TEXT NOT NULL,
          -- 重复模式：once 一次性 / daily 每天固定时刻 / interval 每隔 N 分钟
          repeat_mode TEXT NOT NULL DEFAULT 'once' CHECK (repeat_mode IN ('once', 'daily', 'interval')),
          -- 下一次到点时刻（毫秒时间戳）；once 为绝对时刻，daily 为当天 HH:MM，interval 为当前轮结束时刻
          end_at INTEGER NOT NULL,
          -- 周期总长（毫秒）：once 为创建时长，daily 为 24h，interval 为 interval_minutes*60000；用于水位进度计算
          total_ms INTEGER NOT NULL DEFAULT 0,
          -- interval 专用：间隔分钟数
          interval_minutes INTEGER,
          -- 暂停：once 冻结剩余时长，daily/interval 到点不提醒
          paused INTEGER NOT NULL DEFAULT 0,
          -- once 暂停时冻结的剩余毫秒（恢复时 end_at = now + paused_remaining_ms）
          paused_remaining_ms INTEGER,
          -- 工作台卡片不可见导致的自动冻结（区别于手动暂停；卡片恢复显示或浮窗浮起时自动恢复）
          auto_paused INTEGER NOT NULL DEFAULT 0,
          -- once 到点后置 1（卡片灰态，等手动删除）；daily/interval 永不置 1
          finished INTEGER NOT NULL DEFAULT 0,
          -- 浮窗状态与位置（浮起时创建独立透明圆窗，位置随拖动持久化）
          floated INTEGER NOT NULL DEFAULT 0,
          float_x REAL,
          float_y REAL,
          created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now')),
          updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now'))
        );

        -- AI 助手工作区（ADR 0018）：一个用户指定的目录 + 归属它的会话；path 存 canonicalize 后的绝对路径。
        -- 默认工作区（is_default=1）由迁移保证存在且唯一（升为默认的同路径行也算），常驻不可删
        CREATE TABLE IF NOT EXISTS workspaces (
          id INTEGER PRIMARY KEY AUTOINCREMENT,
          name TEXT NOT NULL,
          path TEXT NOT NULL UNIQUE,
          is_default INTEGER NOT NULL DEFAULT 0,
          -- 工作区记忆笔记 id（速记「AI 记忆」文件夹，跨会话共享；0 = 尚无）
          memory_note_id INTEGER NOT NULL DEFAULT 0,
          created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now')),
          updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now'))
        );

        CREATE TABLE IF NOT EXISTS chat_sessions (
          id INTEGER PRIMARY KEY AUTOINCREMENT,
          title TEXT NOT NULL DEFAULT '新对话',
          model_name TEXT NOT NULL DEFAULT '',
          created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now')),
          updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now')),
          -- 会话级累计 token（每轮回复完成后累加，用于面板顶部实时统计）
          tokens_input INTEGER NOT NULL DEFAULT 0,
          tokens_output INTEGER NOT NULL DEFAULT 0,
          tokens_cache_read INTEGER NOT NULL DEFAULT 0,
          tokens_reasoning INTEGER NOT NULL DEFAULT 0,
          -- 会话级累计生成耗时（毫秒），用于计算 TPS（输出 token / 秒）
          elapsed_ms INTEGER NOT NULL DEFAULT 0,
          -- 知识库问答范围 JSON（null=普通对话；kind=all /
          -- kind=collection 带 id / kind=document 带 id）
          kb_scope TEXT,
          -- 会话类型：'chat' = 普通对话（绑定工作区）；'kb' = 知识库问答专用会话（不注入工作区上下文）
          kind TEXT NOT NULL DEFAULT 'chat',
          -- 会话级推理等级：'' = 跟随模型配置；'off' / 'low' / 'medium' / 'high' = 覆盖模型思考模式
          thinking_mode TEXT NOT NULL DEFAULT '',
          -- 最近一次模型调用的输入 token 数（含缓存；0 = 尚无）——上下文比例 = 它 / 模型窗口
          last_input_tokens INTEGER NOT NULL DEFAULT 0,
          -- 最近一次请求中工具占用的上下文（估算 tokens：工具定义 schema + 历史工具调用与结果）
          last_tool_context_tokens INTEGER NOT NULL DEFAULT 0,
          -- 长会话自动压缩（2026-12-30）：更早 turn 的结构化摘要（空 = 未压缩）+
          -- 已被摘要覆盖到的消息边界（id ≤ 它的消息不再进模型上下文，库里完整保留供界面显示）
          compacted_summary TEXT NOT NULL DEFAULT '',
          compacted_before_msg_id INTEGER NOT NULL DEFAULT 0,
          -- 会话记忆笔记 id（速记「AI 记忆」文件夹；0 = 尚无）。compacted_summary 是它的降级副本
          memory_note_id INTEGER NOT NULL DEFAULT 0,
          -- 所属工作区（ADR 0018）：创建时固定；0 只出现在迁移前的老数据里，迁移回填为默认工作区
          workspace_id INTEGER NOT NULL DEFAULT 0
        );

        CREATE TABLE IF NOT EXISTS chat_messages (
          id INTEGER PRIMARY KEY AUTOINCREMENT,
          session_id INTEGER NOT NULL REFERENCES chat_sessions(id) ON DELETE CASCADE,
          -- 一次用户输入 = 一个 turn：时间线 UI 分组（§7）、上下文截断（§4）、服务端积分计费（§8）共用
          turn_id TEXT,
          role TEXT NOT NULL CHECK (role IN ('user', 'assistant', 'tool')),
          content TEXT NOT NULL DEFAULT '',
          -- assistant 消息携带的工具调用请求（JSON 数组 [{id, name, arguments}]）
          tool_calls TEXT,
          -- tool 消息：对应的调用 id / 工具名 / 结果状态（ok / error / denied）
          tool_call_id TEXT,
          tool_name TEXT,
          tool_status TEXT,
          -- 隐藏消息（ADR 0018 缓存优化）：进模型上下文但界面不显示——每回合的时间 <system-reminder>
          hidden INTEGER NOT NULL DEFAULT 0,
          -- 附件（ADR 0018）：JSON 数组 [{name, kind: image|text, size, path}]，文件存 chat-attachments/<session>/
          attachments TEXT NOT NULL DEFAULT '',
          -- 结构化附加数据（JSON）：tool 消息携带写删工具的 FileChange，重开会话按 turn 还原产物卡片
          meta TEXT,
          -- 推理模型的思维链（assistant 消息；界面「思考过程」折叠块），不进模型上下文
          reasoning TEXT,
          created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now'))
        );

        CREATE TABLE IF NOT EXISTS clipboard_history (
          id INTEGER PRIMARY KEY AUTOINCREMENT,
          content TEXT NOT NULL,
          html TEXT,
          source_app TEXT,
          is_pinned INTEGER NOT NULL DEFAULT 0,
          kind TEXT NOT NULL DEFAULT 'text',
          image_path TEXT,
          file_paths TEXT,
          created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now')),
          updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now'))
        );

        CREATE INDEX IF NOT EXISTS idx_notes_updated ON notes(updated_at DESC);
        CREATE INDEX IF NOT EXISTS idx_note_tags_tag ON note_tags(tag_id);
        CREATE INDEX IF NOT EXISTS idx_todos_created ON todos(created_at DESC);
        -- 注意：idx_todos_parent / idx_todos_remind 不能放进本批次——老库的 todos 表
        -- 尚无 parent_id/remind_at 列，CREATE INDEX 会在补列迁移前失败；
        -- 两者统一在 migrate() 尾部（ALTER 补列之后）创建。
        CREATE INDEX IF NOT EXISTS idx_countdowns_end ON countdowns(end_at);
        CREATE INDEX IF NOT EXISTS idx_chat_messages_session ON chat_messages(session_id, id);
        CREATE INDEX IF NOT EXISTS idx_clipboard_updated ON clipboard_history(updated_at DESC);
        ",
    )?;

    // ---- 知识库（docs/knowledge-base-builtin-plan.md §5）----
    // 全部 IF NOT EXISTS：老库启动自动建表；FTS5 用的是 bundled SQLite（已带 FTS5 + trigram）。
    // 派生数据：kb_chunks 是唯一真相源；kb_chunks_fts 随 chunks 重建，kb_vectors 可随时重算。
    conn.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS kb_collections (
          id INTEGER PRIMARY KEY AUTOINCREMENT,
          name TEXT NOT NULL UNIQUE,
          color TEXT NOT NULL DEFAULT '',
          sort_order INTEGER NOT NULL DEFAULT 0,
          created_at TEXT NOT NULL,
          updated_at TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS kb_documents (
          id INTEGER PRIMARY KEY AUTOINCREMENT,
          collection_id INTEGER REFERENCES kb_collections(id) ON DELETE SET NULL,
          title TEXT NOT NULL,
          source_kind TEXT NOT NULL DEFAULT 'file',
          source_url TEXT NOT NULL DEFAULT '',
          source_note_id INTEGER,
          file_path TEXT NOT NULL DEFAULT '',
          mime TEXT NOT NULL DEFAULT '',
          ext TEXT NOT NULL DEFAULT '',
          size_bytes INTEGER NOT NULL DEFAULT 0,
          page_count INTEGER,
          content_hash TEXT NOT NULL DEFAULT '',
          status TEXT NOT NULL DEFAULT 'queued',
          error TEXT NOT NULL DEFAULT '',
          chunk_count INTEGER NOT NULL DEFAULT 0,
          is_favorite INTEGER NOT NULL DEFAULT 0,
          vector_state TEXT NOT NULL DEFAULT 'none',
          vector_error TEXT NOT NULL DEFAULT '',
          context_state TEXT NOT NULL DEFAULT 'none',
          context_error TEXT NOT NULL DEFAULT '',
          -- 上次建索引时的切块方式：single / parent_child（设置开关变更后据此提示需重新索引）
          index_mode TEXT NOT NULL DEFAULT '',
          progress INTEGER NOT NULL DEFAULT 0,
          created_at TEXT NOT NULL,
          updated_at TEXT NOT NULL,
          indexed_at TEXT
        );
        CREATE INDEX IF NOT EXISTS idx_kb_documents_collection ON kb_documents(collection_id);
        CREATE INDEX IF NOT EXISTS idx_kb_documents_status ON kb_documents(status);
        CREATE INDEX IF NOT EXISTS idx_kb_documents_hash ON kb_documents(content_hash);

        CREATE TABLE IF NOT EXISTS kb_chunks (
          id INTEGER PRIMARY KEY AUTOINCREMENT,
          document_id INTEGER NOT NULL REFERENCES kb_documents(id) ON DELETE CASCADE,
          ord INTEGER NOT NULL,
          page INTEGER,
          heading TEXT NOT NULL DEFAULT '',
          text TEXT NOT NULL,
          char_len INTEGER NOT NULL DEFAULT 0,
          parent_id INTEGER REFERENCES kb_chunks(id) ON DELETE CASCADE,
          is_parent INTEGER NOT NULL DEFAULT 0,
          context_prefix TEXT NOT NULL DEFAULT ''
        );
        CREATE INDEX IF NOT EXISTS idx_kb_chunks_parent ON kb_chunks(parent_id);
        CREATE INDEX IF NOT EXISTS idx_kb_chunks_doc ON kb_chunks(document_id, ord);

        CREATE VIRTUAL TABLE IF NOT EXISTS kb_chunks_fts USING fts5(
          text, heading, doc_title, tokenize = 'trigram'
        );

        CREATE TABLE IF NOT EXISTS kb_vectors (
          chunk_id INTEGER PRIMARY KEY REFERENCES kb_chunks(id) ON DELETE CASCADE,
          model_key TEXT NOT NULL,
          dim INTEGER NOT NULL,
          vec BLOB NOT NULL,
          created_at TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_kb_vectors_model ON kb_vectors(model_key);

        -- kb_chunks 删除（含文档级联、重新索引先清旧块）时同步清 FTS 行；
        -- recursive_triggers=ON（init/init_in_memory 已开）保证级联也触发这把清理。
        CREATE TRIGGER IF NOT EXISTS kb_chunks_fts_delete
        AFTER DELETE ON kb_chunks
        BEGIN
          DELETE FROM kb_chunks_fts WHERE rowid = old.id;
        END;
        ",
    )?;

    // ---- 旧版本迁移（分组模型 -> 合一模型） ----

    // 旧 resources 表含 group_id 列：重建为合一表，去掉分组外键
    let cols: Vec<String> = conn
        .prepare("PRAGMA table_info(resources)")?
        .query_map([], |row| row.get(1))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    if cols.iter().any(|c| c == "group_id") {
        // 旧表可能缺 last_launched_at（极早期版本），重建前先补上，保证 SELECT 不失败
        if !cols.iter().any(|c| c == "last_launched_at") {
            conn.execute("ALTER TABLE resources ADD COLUMN last_launched_at TEXT", [])?;
        }
        conn.execute_batch(
            "
            ALTER TABLE resources RENAME TO resources_old;
            CREATE TABLE resources (
              id INTEGER PRIMARY KEY AUTOINCREMENT,
              kind TEXT NOT NULL CHECK (kind IN ('app', 'web', 'file')),
              name TEXT NOT NULL,
              target TEXT NOT NULL,
              category TEXT,
              icon TEXT,
              args TEXT,
              sort_order INTEGER NOT NULL DEFAULT 0,
              last_launched_at TEXT,
              created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now')),
              updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now'))
            );
            INSERT INTO resources (id, kind, name, target, icon, args, sort_order, last_launched_at, created_at, updated_at)
              SELECT id, kind, name, target, icon, args, sort_order, last_launched_at, created_at, updated_at FROM resources_old;
            DROP TABLE resources_old;
            ",
        )?;
    }

    // 旧 files 表：全部并入 resources（kind='file'，target=path，category 保留），然后删除
    if table_exists(conn, "files") {
        conn.execute(
            "INSERT INTO resources (kind, name, target, category, created_at, updated_at)
             SELECT 'file', name, path, category, created_at, updated_at FROM files",
            [],
        )?;
        conn.execute("DROP TABLE files", [])?;
    }

    // 旧 groups 表及其索引：数据层已合一，不再使用
    if table_exists(conn, "groups") {
        conn.execute("DROP TABLE groups", [])?;
    }
    conn.execute("DROP INDEX IF EXISTS idx_resources_group", [])?;
    conn.execute("DROP INDEX IF EXISTS idx_files_category", [])?;

    // 旧 ai_usage 表：AI 用量统计已拆分为扩展（com.x-hub.token-stats），宿主不再使用，删表清残留
    if table_exists(conn, "ai_usage") {
        conn.execute("DROP TABLE ai_usage", [])?;
    }
    conn.execute("DROP INDEX IF EXISTS idx_ai_usage_time", [])?;

    // 兜底：resources 表缺 last_launched_at 列时补充
    let cols: Vec<String> = conn
        .prepare("PRAGMA table_info(resources)")?
        .query_map([], |row| row.get(1))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    if !cols.iter().any(|c| c == "last_launched_at") {
        conn.execute("ALTER TABLE resources ADD COLUMN last_launched_at TEXT", [])?;
    }

    // 索引建立在迁移完成之后（旧表重建前没有 category 列，不能提前建）
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_resources_category ON resources(category)",
        [],
    )?;

    // 速达小类（ADR 0012）：大类（resources.kind）下单归属的小类库。
    // 文件大类的 7 个内置 category 直接作为初始小类并入（名称与前端 utils/categories.ts
    // 逐字一致），「其他」暂承接默认小类（细则待用户确认）；应用/网页初始为空、按需新建。
    // INSERT OR IGNORE + UNIQUE(kind,name) 保证幂等，老库升级与新装库都只补缺、不覆盖。
    conn.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS resource_subcategories (
          id INTEGER PRIMARY KEY AUTOINCREMENT,
          kind TEXT NOT NULL CHECK (kind IN ('app', 'web', 'file')),
          name TEXT NOT NULL,
          sort_order INTEGER NOT NULL DEFAULT 0,
          is_default INTEGER NOT NULL DEFAULT 0,
          UNIQUE (kind, name)
        );

        INSERT OR IGNORE INTO resource_subcategories (kind, name, sort_order, is_default) VALUES
          ('file', '文件夹', 0, 0),
          ('file', '文档', 1, 0),
          ('file', '图片', 2, 0),
          ('file', '视频', 3, 0),
          ('file', '音频', 4, 0),
          ('file', '压缩包', 5, 0),
          ('file', '其他', 6, 1);
        ",
    )?;

    // 速达分区：「全部」tab 的自定义成组陈列，独立于小类（无 kind 维度、无层级、跨大类混居）。
    // 一个分区都没有时「全部」保持平铺，行为与分区功能引入前完全一致；成员经
    // resources.zone_id 关联（NULL = 未分区），不设外键约束，级联在 repo::zone 单事务手工做。
    // cols/rows = 分区框尺寸（卡片格数，新建默认 3×2）：是**下限**——内容超出时前端按行自动
    // 膨胀，尺寸只决定空框的最小占位与拖拽缩放的吸附单元。
    conn.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS resource_zones (
          id INTEGER PRIMARY KEY AUTOINCREMENT,
          name TEXT NOT NULL UNIQUE,
          sort_order INTEGER NOT NULL DEFAULT 0,
          cols INTEGER NOT NULL DEFAULT 3,
          rows INTEGER NOT NULL DEFAULT 2,
          scale REAL
        );
        ",
    )?;
    // 老库（分区功能首版建的表）补尺寸列，默认 3×2；scale 为分区级图标缩放覆盖
    // （NULL = 跟随全局 suda_icon_scale，issue #37）
    let zone_cols: Vec<String> = conn
        .prepare("PRAGMA table_info(resource_zones)")?
        .query_map([], |row| row.get(1))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    if !zone_cols.iter().any(|c| c == "cols") {
        conn.execute(
            "ALTER TABLE resource_zones ADD COLUMN cols INTEGER NOT NULL DEFAULT 3",
            [],
        )?;
    }
    if !zone_cols.iter().any(|c| c == "rows") {
        conn.execute(
            "ALTER TABLE resource_zones ADD COLUMN rows INTEGER NOT NULL DEFAULT 2",
            [],
        )?;
    }
    if !zone_cols.iter().any(|c| c == "scale") {
        conn.execute("ALTER TABLE resource_zones ADD COLUMN scale REAL", [])?;
    }
    let cols: Vec<String> = conn
        .prepare("PRAGMA table_info(resources)")?
        .query_map([], |row| row.get(1))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    if !cols.iter().any(|c| c == "zone_id") {
        conn.execute("ALTER TABLE resources ADD COLUMN zone_id INTEGER", [])?;
    }
    // 速达「说明 / 备注 / 备注标签」（备注为 DPAPI 密文，见 secret.rs）：幂等补列
    for (col, def) in [
        ("description", "TEXT"),
        ("remark", "TEXT"),
        ("remark_label", "TEXT"),
        ("is_command", "INTEGER NOT NULL DEFAULT 0"),
        // 允许多开（issue #64，仅 app）：true = 点击时不再把已运行窗口调度前台，直接再起一个实例。
        // 旧库默认 0（保持原「单开/已运行则前台」行为）。
        ("allow_multi", "INTEGER NOT NULL DEFAULT 0"),
    ] {
        if !cols.iter().any(|c| c == col) {
            conn.execute(&format!("ALTER TABLE resources ADD COLUMN {col} {def}"), [])?;
        }
    }

    // 旧 chat_sessions 表缺 token 累计列：逐列补齐（ALTER TABLE ADD COLUMN 幂等）
    let chat_cols: Vec<String> = conn
        .prepare("PRAGMA table_info(chat_sessions)")?
        .query_map([], |row| row.get(1))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    for (col, def) in [
        ("tokens_input", "INTEGER NOT NULL DEFAULT 0"),
        ("tokens_output", "INTEGER NOT NULL DEFAULT 0"),
        ("tokens_cache_read", "INTEGER NOT NULL DEFAULT 0"),
        ("tokens_reasoning", "INTEGER NOT NULL DEFAULT 0"),
        ("elapsed_ms", "INTEGER NOT NULL DEFAULT 0"),
        ("kb_scope", "TEXT"),
        ("kind", "TEXT NOT NULL DEFAULT 'chat'"),
        ("thinking_mode", "TEXT NOT NULL DEFAULT ''"),
        ("last_input_tokens", "INTEGER NOT NULL DEFAULT 0"),
        ("last_tool_context_tokens", "INTEGER NOT NULL DEFAULT 0"),
        // 长会话压缩（2026-12-30）：摘要 + 已覆盖的消息边界
        ("compacted_summary", "TEXT NOT NULL DEFAULT ''"),
        ("compacted_before_msg_id", "INTEGER NOT NULL DEFAULT 0"),
        // 所属工作区（ADR 0018）：老库补列后由 ensure_default 回填为默认工作区
        ("workspace_id", "INTEGER NOT NULL DEFAULT 0"),
    ] {
        if !chat_cols.iter().any(|c| c == col) {
            conn.execute(
                &format!("ALTER TABLE chat_sessions ADD COLUMN {col} {def}"),
                [],
            )?;
        }
    }

    // ---- Agent 底座（#t42 / 计划 §6）：chat_messages 重建表 ----
    // 老表 CHECK 只放行 user/assistant 且无 turn_id/tool_* 列，CHECK 无法 ALTER →
    // 照 resources 重建表的既有模式：识别「无 turn_id 列」的老库，整表重建 + 老数据搬迁。
    let chat_msg_cols: Vec<String> = conn
        .prepare("PRAGMA table_info(chat_messages)")?
        .query_map([], |row| row.get(1))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    if !chat_msg_cols.iter().any(|c| c == "turn_id") {
        // 整段包一个事务：SQLite DDL 可事务化，中途崩溃（断电/被杀）时整体回滚——
        // 不包的话停在中间态（新表已带 turn_id 列）会让幂等判定跳过重建，
        // 老数据永久滞留在 chat_messages_old 里无人再读
        conn.execute_batch(
            "
            BEGIN;
            ALTER TABLE chat_messages RENAME TO chat_messages_old;
            CREATE TABLE chat_messages (
              id INTEGER PRIMARY KEY AUTOINCREMENT,
              session_id INTEGER NOT NULL REFERENCES chat_sessions(id) ON DELETE CASCADE,
              turn_id TEXT,
              role TEXT NOT NULL CHECK (role IN ('user', 'assistant', 'tool')),
              content TEXT NOT NULL DEFAULT '',
              tool_calls TEXT,
              tool_call_id TEXT,
              tool_name TEXT,
              tool_status TEXT,
              hidden INTEGER NOT NULL DEFAULT 0,
              attachments TEXT NOT NULL DEFAULT '',
              meta TEXT,
              reasoning TEXT,
              created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now'))
            );
            INSERT INTO chat_messages (id, session_id, turn_id, role, content, created_at)
              SELECT id, session_id, NULL, role, content, created_at FROM chat_messages_old;
            DROP TABLE chat_messages_old;

            -- 老数据回填 turn：user 消息开新 turn（legacy_<id>），其后 assistant 归入
            -- 最近一条 user 的 turn。老对话在时间线 UI（按 turn 分组）里同样成组；
            -- 老库没有工具消息，tool_* 列保持 NULL。连跑两次时 turn_id 已非 NULL，天然幂等。
            UPDATE chat_messages
               SET turn_id = 'legacy_' || id
             WHERE role = 'user' AND turn_id IS NULL;
            UPDATE chat_messages
               SET turn_id = 'legacy_' || (
                     SELECT MAX(p.id) FROM chat_messages p
                      WHERE p.session_id = chat_messages.session_id
                        AND p.role = 'user' AND p.id <= chat_messages.id
                   )
             WHERE role = 'assistant' AND turn_id IS NULL;
            COMMIT;
            ",
        )?;
    }
    // turn 索引在重建之后创建：重建把旧表连同其索引一起删了（session 索引也要补回）
    conn.execute_batch(
        "
        CREATE INDEX IF NOT EXISTS idx_chat_messages_session ON chat_messages(session_id, id);
        CREATE INDEX IF NOT EXISTS idx_chat_messages_turn ON chat_messages(session_id, turn_id, id);
        ",
    )?;
    // 已有 turn_id 列（未触发重建）的库补 hidden 列（ADR 0018 缓存优化：时间 reminder 不显示）
    let msg_cols: Vec<String> = conn
        .prepare("PRAGMA table_info(chat_messages)")?
        .query_map([], |row| row.get(1))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    if !msg_cols.iter().any(|c| c == "hidden") {
        conn.execute(
            "ALTER TABLE chat_messages ADD COLUMN hidden INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    // 附件列（ADR 0018）：同上幂等补齐
    if !msg_cols.iter().any(|c| c == "attachments") {
        conn.execute(
            "ALTER TABLE chat_messages ADD COLUMN attachments TEXT NOT NULL DEFAULT ''",
            [],
        )?;
    }
    // meta 列（回合产物卡片）：tool 消息的文件改动记录；NULL = 无
    if !msg_cols.iter().any(|c| c == "meta") {
        conn.execute("ALTER TABLE chat_messages ADD COLUMN meta TEXT", [])?;
    }
    // reasoning 列（思维链）：assistant 消息的思考过程；NULL = 无 / 非推理模型
    if !msg_cols.iter().any(|c| c == "reasoning") {
        conn.execute("ALTER TABLE chat_messages ADD COLUMN reasoning TEXT", [])?;
    }
    // 记忆笔记 id（2027-01-01）：会话与工作区各自指向速记「AI 记忆」里的那篇笔记；幂等补列
    let sess_cols: Vec<String> = conn
        .prepare("PRAGMA table_info(chat_sessions)")?
        .query_map([], |row| row.get(1))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    if !sess_cols.iter().any(|c| c == "memory_note_id") {
        conn.execute("ALTER TABLE chat_sessions ADD COLUMN memory_note_id INTEGER NOT NULL DEFAULT 0", [])?;
    }
    let ws_cols: Vec<String> = conn
        .prepare("PRAGMA table_info(workspaces)")?
        .query_map([], |row| row.get(1))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    if !ws_cols.iter().any(|c| c == "memory_note_id") {
        conn.execute("ALTER TABLE workspaces ADD COLUMN memory_note_id INTEGER NOT NULL DEFAULT 0", [])?;
    }

    // ---- 工作区路径归一（2026-12-31）：早期把 canonicalize 结果连 `\\?\` verbatim 前缀一起落了库，
// 前缀跟着漏到工作区切换器 / system prompt / 工具摘要里；现在落库前已剥（commands::canonical_workspace_path），
// 这里把存量一并归一。剥完与另一条撞 UNIQUE（同一目录两种形态各一条）时保留后者、跳过本条 ----
    {
        let rows: Vec<(i64, String)> = conn
            .prepare("SELECT id, path FROM workspaces")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        for (id, path) in rows {
            let plain = crate::paths::simplify_path(std::path::Path::new(&path)).to_string_lossy().into_owned();
            if plain != path {
                match conn.execute("UPDATE OR IGNORE workspaces SET path = ?1 WHERE id = ?2", rusqlite::params![plain, id]) {
                    Ok(0) => {
                        // 撞 UNIQUE：同一目录已有 plain 形态的行 → 把本条会话迁过去、合并默认标记，删掉重复行
                        let target: Option<i64> = conn
                            .query_row(
                                "SELECT id FROM workspaces WHERE path = ?1 AND id != ?2 LIMIT 1",
                                rusqlite::params![plain, id],
                                |r| r.get(0),
                            )
                            .ok();
                        if let Some(tid) = target {
                            let _ = conn.execute(
                                "UPDATE chat_sessions SET workspace_id = ?1 WHERE workspace_id = ?2",
                                rusqlite::params![tid, id],
                            );
                            let is_def: i64 = conn
                                .query_row("SELECT is_default FROM workspaces WHERE id = ?1", rusqlite::params![id], |r| r.get(0))
                                .unwrap_or(0);
                            if is_def != 0 {
                                let _ = conn.execute("UPDATE workspaces SET is_default = 0 WHERE id = ?1", rusqlite::params![id]);
                                let _ = conn.execute("UPDATE workspaces SET is_default = 1 WHERE id = ?1", rusqlite::params![tid]);
                            }
                            let _ = conn.execute("DELETE FROM workspaces WHERE id = ?1", rusqlite::params![id]);
                            log::info!("工作区 #{id} 与 #{tid} 指向同一目录，已合并（会话迁移、重复行删除）");
                        } else {
                            log::warn!("工作区 #{id} 路径归一撞 UNIQUE 且找不到已有行：{path}");
                        }
                    }
                    Ok(_) => {}
                    Err(e) => log::warn!("工作区 #{id} 路径归一失败：{e}"),
                }
            }
        }
    }

    // ---- AI 助手工作区（ADR 0018）：保证默认工作区存在，老会话归入它（幂等；只写行不建目录）----
    crate::repo::workspace::ensure_default(conn)?;

    // 剪贴板历史从「纯文本」升级为「文本/图片/文件」三类型：逐列补齐（ALTER TABLE ADD COLUMN 幂等）
    let clip_cols: Vec<String> = conn
        .prepare("PRAGMA table_info(clipboard_history)")?
        .query_map([], |row| row.get(1))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    for (col, def) in [
        ("kind", "TEXT NOT NULL DEFAULT 'text'"),
        ("image_path", "TEXT"),
        ("file_paths", "TEXT"),
    ] {
        if !clip_cols.iter().any(|c| c == col) {
            conn.execute(
                &format!("ALTER TABLE clipboard_history ADD COLUMN {col} {def}"),
                [],
            )?;
        }
    }

    // 倒计时表补 auto_paused 列（工作台卡片不可见时的自动冻结标记，ALTER TABLE ADD COLUMN 幂等）
    let cd_cols: Vec<String> = conn
        .prepare("PRAGMA table_info(countdowns)")?
        .query_map([], |row| row.get(1))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    if !cd_cols.iter().any(|c| c == "auto_paused") {
        conn.execute(
            "ALTER TABLE countdowns ADD COLUMN auto_paused INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }

    // 待办表补截止/提醒/子待办列（v0.3.4，ALTER TABLE ADD COLUMN 幂等；
    // parent_id 带 REFERENCES 子句时 SQLite 要求默认值为 NULL，恰好就是所需默认）
    let todo_cols: Vec<String> = conn
        .prepare("PRAGMA table_info(todos)")?
        .query_map([], |row| row.get(1))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    if !todo_cols.iter().any(|c| c == "due_at") {
        conn.execute("ALTER TABLE todos ADD COLUMN due_at INTEGER", [])?;
    }
    if !todo_cols.iter().any(|c| c == "remind_at") {
        conn.execute("ALTER TABLE todos ADD COLUMN remind_at INTEGER", [])?;
    }
    if !todo_cols.iter().any(|c| c == "remind_fired") {
        conn.execute(
            "ALTER TABLE todos ADD COLUMN remind_fired INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    // 提醒通知方式（弹窗/声音组合；'' = 老数据按 popup 处理，历史行为零变化）
    if !todo_cols.iter().any(|c| c == "remind_notify_mode") {
        conn.execute(
            "ALTER TABLE todos ADD COLUMN remind_notify_mode TEXT NOT NULL DEFAULT ''",
            [],
        )?;
    }
    if !todo_cols.iter().any(|c| c == "parent_id") {
        conn.execute(
            "ALTER TABLE todos ADD COLUMN parent_id INTEGER REFERENCES todos(id) ON DELETE CASCADE",
            [],
        )?;
    }
    // 待办手动排序位（v0.4.3，拖拽排序；NULL = 未手动排序）
    if !todo_cols.iter().any(|c| c == "sort_order") {
        conn.execute("ALTER TABLE todos ADD COLUMN sort_order INTEGER", [])?;
    }
    // 乐观锁版本号（局域网同步冲突检测：写回时 WHERE version 比对，每次 +1）
    if !todo_cols.iter().any(|c| c == "version") {
        conn.execute(
            "ALTER TABLE todos ADD COLUMN version INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    // 待办 v1（标签 / 置顶 / 周期）：描述 / 置顶 / 周期规则列。全部可空或带 DEFAULT，
    // 老库启动即补齐，零数据改造（与 v0.3.4 补列的既有模式一致）。
    if !todo_cols.iter().any(|c| c == "description") {
        conn.execute(
            "ALTER TABLE todos ADD COLUMN description TEXT NOT NULL DEFAULT ''",
            [],
        )?;
    }
    if !todo_cols.iter().any(|c| c == "pinned") {
        conn.execute(
            "ALTER TABLE todos ADD COLUMN pinned INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    if !todo_cols.iter().any(|c| c == "repeat_mode") {
        conn.execute(
            "ALTER TABLE todos ADD COLUMN repeat_mode TEXT NOT NULL DEFAULT 'once'",
            [],
        )?;
    }
    for col in [
        "repeat_every",
        "repeat_weekdays",
        "repeat_month_day",
        "repeat_month_nth",
        "repeat_end_at",
        "repeat_count",
    ] {
        if !todo_cols.iter().any(|c| c == col) {
            conn.execute(&format!("ALTER TABLE todos ADD COLUMN {col} INTEGER"), [])?;
        }
    }
    for col in ["repeat_unit", "repeat_end_mode", "repeat_last_done_at"] {
        if !todo_cols.iter().any(|c| c == col) {
            conn.execute(&format!("ALTER TABLE todos ADD COLUMN {col} TEXT"), [])?;
        }
    }
    if !todo_cols.iter().any(|c| c == "repeat_done_count") {
        conn.execute(
            "ALTER TABLE todos ADD COLUMN repeat_done_count INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    // 四象限归置列（v0.9.14，priority 退役）：补列 + 存量一次性回填。
    // 回填启发式（设计访谈 Q9-A 定案）：重要 = priority ∈ {1,2}；紧急 = 有截止且 ≤3 天或已逾期。
    // 只在补列这一次回填，之后永不自动重算，归置只随用户拖拽/圆点点击改写。
    if !todo_cols.iter().any(|c| c == "quadrant") {
        conn.execute(
            "ALTER TABLE todos ADD COLUMN quadrant INTEGER NOT NULL DEFAULT 4",
            [],
        )?;
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        let rows: Vec<(i64, i64, Option<i64>)> = conn
            .prepare("SELECT id, priority, due_at FROM todos")?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (id, priority, due_at) in rows {
            conn.execute(
                "UPDATE todos SET quadrant = ?1 WHERE id = ?2",
                rusqlite::params![backfill_quadrant(priority, due_at, now_ms), id],
            )?;
        }
    }
    // 提示词标签（类型标签）：逗号分隔的标签名串，空串 = 无标签。
    // 用单列 TEXT 而非关联表：标签是提示词自己的轻量分类（无颜色/无跨实体引用，
    // 与笔记/待办那两套标签体系无关），量级是几十个自由词，拆表只带来 JOIN 成本。
    // 与 univer 之类的重字段无关，ALTER TABLE ADD COLUMN 幂等补齐即可。
    let snippet_cols: Vec<String> = conn
        .prepare("PRAGMA table_info(snippets)")?
        .query_map([], |row| row.get(1))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    if !snippet_cols.iter().any(|c| c == "tags") {
        conn.execute(
            "ALTER TABLE snippets ADD COLUMN tags TEXT NOT NULL DEFAULT ''",
            [],
        )?;
    }
    // 便签/浮窗便签表补乐观锁版本号
    let sticky_cols: Vec<String> = conn
        .prepare("PRAGMA table_info(stickies)")?
        .query_map([], |row| row.get(1))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    if !sticky_cols.iter().any(|c| c == "version") {
        conn.execute(
            "ALTER TABLE stickies ADD COLUMN version INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    let detached_cols: Vec<String> = conn
        .prepare("PRAGMA table_info(detached_stickies)")?
        .query_map([], |row| row.get(1))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    if !detached_cols.iter().any(|c| c == "version") {
        conn.execute(
            "ALTER TABLE detached_stickies ADD COLUMN version INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_todos_parent ON todos(parent_id)",
        [],
    )?;
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_todos_remind ON todos(remind_at)",
        [],
    )?;
    // 待办升级新增索引：同样必须在补列之后创建（老库此时才具备这些列）
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_todo_tag_links_tag ON todo_tag_links(tag_id)",
        [],
    )?;
    // 曾建的 idx_todos_repeat 已移除：全工程没有按 repeat_mode 等值过滤的查询
    // （周期展开用 `repeat_mode <> 'once'`，SQLite 不走索引），它只让每次写 todos
    // 多维护一棵 B 树。老库在这里顺手删掉。
    conn.execute("DROP INDEX IF EXISTS idx_todos_repeat", [])?;

    // ---- 速记改造（docs/speednote-plan.md）：文件夹树 / 回收站 / 剪藏来源 / 双链 ----
    // 文件夹树（ADR 0015：单归属、可嵌套不限深度、删除不级联——笔记与子文件夹在
    // repo 层事务内上移一级，这里的 ON DELETE SET NULL 只是兜底）；builtin=1 不可改名/删除。
    conn.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS note_folders (
          id INTEGER PRIMARY KEY AUTOINCREMENT,
          name TEXT NOT NULL,
          parent_id INTEGER REFERENCES note_folders(id) ON DELETE SET NULL,
          sort_order INTEGER NOT NULL DEFAULT 0,
          builtin INTEGER NOT NULL DEFAULT 0,
          created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now'))
        );

        -- 双链轻量版：引用键 = 标题（不落块 id）。to_note_id 解析到已存在标题时补上；
        -- 引用了不存在的标题保留为「未链接提及」（to_note_id NULL），不算错。
        CREATE TABLE IF NOT EXISTS note_links (
          from_note_id INTEGER NOT NULL REFERENCES notes(id) ON DELETE CASCADE,
          to_note_id INTEGER REFERENCES notes(id) ON DELETE SET NULL,
          to_title TEXT NOT NULL,
          PRIMARY KEY (from_note_id, to_title)
        );
        ",
    )?;
    // notes 补列（老库幂等）：folder_id=NULL=树根；source_url 剪藏来源兼去重键；deleted_at 有值=在回收站
    let note_cols: Vec<String> = conn
        .prepare("PRAGMA table_info(notes)")?
        .query_map([], |row| row.get(1))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    if !note_cols.iter().any(|c| c == "folder_id") {
        conn.execute(
            "ALTER TABLE notes ADD COLUMN folder_id INTEGER REFERENCES note_folders(id) ON DELETE SET NULL",
            [],
        )?;
    }
    if !note_cols.iter().any(|c| c == "source_url") {
        conn.execute(
            "ALTER TABLE notes ADD COLUMN source_url TEXT NOT NULL DEFAULT ''",
            [],
        )?;
    }
    if !note_cols.iter().any(|c| c == "deleted_at") {
        conn.execute("ALTER TABLE notes ADD COLUMN deleted_at TEXT", [])?;
    }
    // 笔记自定义树图标（emoji，用户在标题旁设置；NULL = 默认文件图标）
    if !note_cols.iter().any(|c| c == "icon") {
        conn.execute("ALTER TABLE notes ADD COLUMN icon TEXT", [])?;
    }
    // 笔记手动排序位（组内拖拽；NULL = 未手动排序，同 todos.sort_order 口径）
    if !note_cols.iter().any(|c| c == "sort_order") {
        conn.execute("ALTER TABLE notes ADD COLUMN sort_order INTEGER", [])?;
    }
    // 笔记形态（'text' 文本笔记 / 'sheet' 表格笔记）：表格笔记的 content 存
    // xhub-sheet 协议 URL，文件本体在 notes/files/（见 commands::import_note_sheet）
    if !note_cols.iter().any(|c| c == "kind") {
        conn.execute(
            "ALTER TABLE notes ADD COLUMN kind TEXT NOT NULL DEFAULT 'text'",
            [],
        )?;
    }
    // 标签内置位（「剪藏」标签不可改删；老库无此列）
    let tag_cols: Vec<String> = conn
        .prepare("PRAGMA table_info(tags)")?
        .query_map([], |row| row.get(1))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    if !tag_cols.iter().any(|c| c == "builtin") {
        conn.execute(
            "ALTER TABLE tags ADD COLUMN builtin INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    // 内置项种子（幂等）：「剪藏」文件夹（树根）+「剪藏」标签 +「AI 记忆」文件夹（2027-01-01：
    // 会话 / 工作区记忆笔记的归宿，用户可读可编辑，文件夹本身受保护）。
    // 标签种子必须先认领同名再插入：tags.name UNIQUE，老用户手动建过「剪藏」时
    // 只查 builtin 会撞 UNIQUE → 迁移失败 → 启动死循环。「AI 记忆」同理按名字判重。
    conn.execute_batch(
        "
        INSERT INTO note_folders (name, parent_id, sort_order, builtin)
        SELECT '剪藏', NULL, 0, 1
        WHERE NOT EXISTS (SELECT 1 FROM note_folders WHERE builtin = 1);
        UPDATE note_folders SET builtin = 1, sort_order = 1 WHERE name = 'AI 记忆' AND builtin = 0 AND parent_id IS NULL;
        INSERT INTO note_folders (name, parent_id, sort_order, builtin)
        SELECT 'AI 记忆', NULL, 1, 1
        WHERE NOT EXISTS (SELECT 1 FROM note_folders WHERE name = 'AI 记忆' AND builtin = 1);
        UPDATE tags SET builtin = 1 WHERE name = '剪藏' AND builtin = 0;
        INSERT INTO tags (name, builtin)
        SELECT '剪藏', 1
        WHERE NOT EXISTS (SELECT 1 FROM tags WHERE name = '剪藏');
        ",
    )?;
    // 索引必须在补列之后创建（老库此时才具备这些列）
    conn.execute_batch(
        "
        CREATE INDEX IF NOT EXISTS idx_note_links_to ON note_links(to_note_id);
        CREATE INDEX IF NOT EXISTS idx_notes_folder ON notes(folder_id);
        CREATE INDEX IF NOT EXISTS idx_notes_deleted ON notes(deleted_at);
        CREATE INDEX IF NOT EXISTS idx_notes_source_url ON notes(source_url);
        CREATE INDEX IF NOT EXISTS idx_notes_title ON notes(title);
        ",
    )?;

    migrate_sync(conn)?;

    Ok(())
}

/// 云同步数据层（docs/sync-protocol.md §8.1/§8.2）：补列 + outbox/墓碑/透传表 + 触发器。
///
/// 设计要点：
/// - outbox 以 **本地行 id**（不是 uid）为键：新行插入时 sync_uid 还是 NULL（SQLite 无法在
///   触发器里生成 ULID），uid 由同步引擎在推送前惰性回填（repo::sync::ensure_uids）。
/// - 删除墓碑只在 sync_uid 非空时产生——没拿到过 uid = 从未上过云 = 不需要墓碑。
/// - sync_updated_at 的推进放在 `AFTER UPDATE OF <同步列>` 触发器里：只改本地专有列
///   （remind_fired / copy_count / zone_id …）不推戳、不标脏；触发器自身写 sync_updated_at
///   的 UPDATE 不在列清单里，天然不递归。戳取真实毫秒且 `MAX(now, OLD+1)` 严格单调。
/// - sync_guard 有行 = 引擎正在应用远端数据，触发器全部静默（远端数据不能被当成自己的改动回推）。
fn migrate_sync(conn: &Connection) -> Result<()> {
    // 补列用循环而非逐表硬编码：新增同步实体时只需在这里加一个表名，
    // 不会出现「声明了实体却忘了补列 → outbox 回填 uid 时 SQL 因缺列报错」
    for table in ["todos", "notes", "snippets", "resources"] {
        let cols: Vec<String> = conn
            .prepare(&format!("PRAGMA table_info({table})"))?
            .query_map([], |row| row.get(1))?
            .collect::<rusqlite::Result<Vec<String>>>()?;
        if !cols.iter().any(|c| c == "sync_uid") {
            conn.execute(&format!("ALTER TABLE {table} ADD COLUMN sync_uid TEXT"), [])?;
        }
        if !cols.iter().any(|c| c == "sync_updated_at") {
            conn.execute(&format!("ALTER TABLE {table} ADD COLUMN sync_updated_at INTEGER"), [])?;
        }
    }

    conn.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS sync_outbox (
          entity TEXT NOT NULL,          -- todo / note
          rowid_ref INTEGER NOT NULL,    -- 业务表的本地 id（新行此时还没有 sync_uid）
          op TEXT NOT NULL,              -- upsert / delete
          uid TEXT,                      -- delete 时由触发器写入 OLD.sync_uid（行已删，uid 只在这里）
          PRIMARY KEY (entity, rowid_ref)
        );
        CREATE TABLE IF NOT EXISTS sync_tombstones (
          entity TEXT NOT NULL,
          uid TEXT NOT NULL,             -- 已上过云的行才留墓碑
          deleted_at_ms INTEGER NOT NULL,
          PRIMARY KEY (entity, uid)
        );
        CREATE TABLE IF NOT EXISTS sync_x (
          entity TEXT NOT NULL,
          uid TEXT NOT NULL,
          json TEXT NOT NULL,            -- 手机专有键（x）的透传缓存
          PRIMARY KEY (entity, uid)
        );
        CREATE TABLE IF NOT EXISTS sync_guard (on_ INTEGER NOT NULL);
        CREATE TABLE IF NOT EXISTS sync_meta (k TEXT PRIMARY KEY, v TEXT NOT NULL);
        -- 行级已见 schema_rev（协议级版本，缺省 1）：以 uid 为键而不寄生 sync_x——
        -- x_put 整列覆盖会抹掉它，四张业务表的 sync_uid 又可能为空。
        -- apply 远端成功后写远端 rev；push 成功（ok/equal）后写服务端回的 rev。
        -- repush_if_schema_stale 以「rev < SCHEMA_REV」兜底挑出从未以当前 schema 推过的行。
        CREATE TABLE IF NOT EXISTS sync_schema_rev (
          entity TEXT NOT NULL,
          uid TEXT NOT NULL,
          rev INTEGER NOT NULL,
          PRIMARY KEY (entity, uid)
        );
        ",
    )?;

    // 脏追踪触发器：任何写路径（commands / 扩展桥 / agent 工具 / 周期滚动）都逃不过。
    // outbox 以 rowid 为键，op 取"当前期望状态"——先增后删收敛为一条 delete，不堆事件日志。
    //
    // ---- 时间戳与触发范围（2026-12-21 修「手机完成待办、桌面静默不收」）----
    // 1) `sync_updated_at` / 墓碑 `deleted_at_ms` 用**真实毫秒**：旧实现
    //    `CAST(strftime('%s','now') AS INTEGER) * 1000` 只有整秒精度，同一秒内的多次改动
    //    得到同一个戳（靶子是「单调推进一格」却推不动），手机带毫秒的编辑戳落在同一秒时
    //    会与桌面整秒戳判等 → 引擎按「已收敛」跳过，手机的完成状态就此丢失。
    //    现改为 julianday 毫秒 + `MAX(now_ms, OLD + 1)` 严格单调。
    //    ⚠️ 不能用 `strftime('%s.%f')`：`%f` 输出的是 `SS.SSS`（秒.毫秒）而不是小数秒，
    //    拼出来的是 `1797862284.24.886` 这种非法数字。
    // 2) **只有同步列的变化才推戳、标脏**：UPDATE 触发器改成 `AFTER UPDATE OF <同步列>`。
    //    本地专有列（todos.remind_fired / remind_notify_mode / version、snippets.copy_count /
    //    last_copied_at、resources 的 icon / args / zone_id / last_launched_at / sort_order 等）
    //    不在载荷里，改它们不是「数据变了」——旧实现任何 UPDATE 都推戳，一次提醒触发
    //    （mark_remind_fired）就能把本地的戳推到手机编辑之后，让手机的新内容被静默丢弃。
    //    `sync_uid` / `sync_updated_at` 两列也**不在**清单里：引擎与回填只改这两列时
    //    不该再触发任何标脏（否则 ensure_uids / 父行标脏触发器会递归自激）。
    //    清单 = 载荷里有的列（见 sync::map 各 *_payload），有单测用 PRAGMA table_info 校验
    //    「每列要么在清单里、要么是已知本地专有列」，加新列漏同步会被测试逮住。
    // 3) **全部 DROP + CREATE**（含墓碑触发器）：触发器一旦建过，改 SQL 正文对存量库不生效
    //    （IF NOT EXISTS 直接跳过），老安装会一直用整秒戳的旧口径。
    conn.execute_batch(
        "
        DROP TRIGGER IF EXISTS trg_todo_sync_ins;
        DROP TRIGGER IF EXISTS trg_todo_sync_upd;
        DROP TRIGGER IF EXISTS trg_todo_sync_ts;
        DROP TRIGGER IF EXISTS trg_todo_sync_del;
        DROP TRIGGER IF EXISTS trg_prompt_sync_ins;
        DROP TRIGGER IF EXISTS trg_prompt_sync_upd;
        DROP TRIGGER IF EXISTS trg_prompt_sync_ts;
        DROP TRIGGER IF EXISTS trg_prompt_sync_del;
        DROP TRIGGER IF EXISTS trg_bookmark_sync_ins;
        DROP TRIGGER IF EXISTS trg_bookmark_sync_upd;
        DROP TRIGGER IF EXISTS trg_bookmark_sync_retire;
        DROP TRIGGER IF EXISTS trg_bookmark_sync_ts;
        DROP TRIGGER IF EXISTS trg_bookmark_sync_del;
        DROP TRIGGER IF EXISTS trg_note_sync_ins;
        DROP TRIGGER IF EXISTS trg_note_sync_upd;
        DROP TRIGGER IF EXISTS trg_note_sync_retire;
        DROP TRIGGER IF EXISTS trg_note_sync_ts;
        DROP TRIGGER IF EXISTS trg_note_sync_del;
        DROP TRIGGER IF EXISTS trg_note_sync_leave;

        CREATE TRIGGER trg_todo_sync_ins AFTER INSERT ON todos
        WHEN NOT EXISTS (SELECT 1 FROM sync_guard)
        BEGIN
          INSERT INTO sync_outbox(entity, rowid_ref, op, uid) VALUES ('todo', NEW.id, 'upsert', NULL)
            ON CONFLICT(entity, rowid_ref) DO UPDATE SET op = 'upsert';
        END;

        CREATE TRIGGER trg_todo_sync_upd AFTER UPDATE OF title, done, priority, quadrant, created_at, updated_at, completed_at, due_at, remind_at, parent_id, sort_order, description, pinned, repeat_mode, repeat_every, repeat_unit, repeat_weekdays, repeat_month_day, repeat_month_nth, repeat_end_mode, repeat_end_at, repeat_count, repeat_done_count, repeat_last_done_at ON todos
        WHEN NOT EXISTS (SELECT 1 FROM sync_guard)
        BEGIN
          INSERT INTO sync_outbox(entity, rowid_ref, op, uid) VALUES ('todo', NEW.id, 'upsert', NULL)
            ON CONFLICT(entity, rowid_ref) DO UPDATE SET op = 'upsert';
        END;

        CREATE TRIGGER trg_todo_sync_ts AFTER UPDATE OF title, done, priority, quadrant, created_at, updated_at, completed_at, due_at, remind_at, parent_id, sort_order, description, pinned, repeat_mode, repeat_every, repeat_unit, repeat_weekdays, repeat_month_day, repeat_month_nth, repeat_end_mode, repeat_end_at, repeat_count, repeat_done_count, repeat_last_done_at ON todos
        WHEN NOT EXISTS (SELECT 1 FROM sync_guard)
        BEGIN
          UPDATE todos
             SET sync_updated_at = MAX(CAST(ROUND((julianday('now') - 2440587.5) * 86400000) AS INTEGER),
                                       COALESCE(OLD.sync_updated_at, 0) + 1)
           WHERE id = NEW.id;
        END;

        CREATE TRIGGER trg_todo_sync_del AFTER DELETE ON todos
        WHEN NOT EXISTS (SELECT 1 FROM sync_guard)
        BEGIN
          INSERT INTO sync_outbox(entity, rowid_ref, op, uid) VALUES ('todo', OLD.id, 'delete', OLD.sync_uid)
            ON CONFLICT(entity, rowid_ref) DO UPDATE SET op = 'delete', uid = excluded.uid;
          INSERT OR REPLACE INTO sync_tombstones(entity, uid, deleted_at_ms)
            SELECT 'todo', OLD.sync_uid, CAST(ROUND((julianday('now') - 2440587.5) * 86400000) AS INTEGER)
            WHERE OLD.sync_uid IS NOT NULL;
          DELETE FROM sync_schema_rev
            WHERE entity = 'todo' AND uid = OLD.sync_uid AND OLD.sync_uid IS NOT NULL;
        END;

        /* ---- 笔记（同步实体名 note，业务表 notes）----
           ⚠️ 只同步 kind='text'：表格笔记的正文是一个 `xhub-sheet` 协议 URL，实体文件在
           本机 notes/files/ 下，对端既没有那个文件也没有协议处理器（协议 §12/§8.5 明确
           排除）。不过滤的后果是表格笔记被推上云，手机点开只得到「表格文档读取失败」。

           ⚠️ 「AI 记忆」内置文件夹（含子文件夹）里的笔记是 AI 内部记忆，**不参与云同步**
           （2027-01-01 用户要求）：ins / upd / 标签触发器都按 sync::NOTE_SYNC_FILTER 的等价
           递归子树条件排除；移入该文件夹由 trg_note_sync_leave 发 delete 清理云端副本，
           移出由 upd 重新标脏（引擎在 build 时清墓碑并提升戳，见 engine.rs）。
           谓词必须与 sync::row_filter_of 的 note 分支一致（那边是首推标脏用的）。 */
        CREATE TRIGGER trg_note_sync_ins AFTER INSERT ON notes
        WHEN NEW.kind = 'text' AND NOT EXISTS (SELECT 1 FROM sync_guard)
          AND NOT EXISTS (
            WITH RECURSIVE mem(id) AS (
              SELECT id FROM note_folders WHERE builtin = 1 AND name = 'AI 记忆'
              UNION ALL
              SELECT f.id FROM note_folders f JOIN mem ON f.parent_id = mem.id
            ) SELECT 1 FROM mem WHERE mem.id = NEW.folder_id
          )
        BEGIN
          INSERT INTO sync_outbox(entity, rowid_ref, op, uid) VALUES ('note', NEW.id, 'upsert', NULL)
            ON CONFLICT(entity, rowid_ref) DO UPDATE SET op = 'upsert';
        END;

        CREATE TRIGGER trg_note_sync_upd AFTER UPDATE OF title, content, created_at, updated_at, folder_id, source_url, deleted_at, icon, sort_order ON notes
        WHEN NEW.kind = 'text' AND NOT EXISTS (SELECT 1 FROM sync_guard)
          AND NOT EXISTS (
            WITH RECURSIVE mem(id) AS (
              SELECT id FROM note_folders WHERE builtin = 1 AND name = 'AI 记忆'
              UNION ALL
              SELECT f.id FROM note_folders f JOIN mem ON f.parent_id = mem.id
            ) SELECT 1 FROM mem WHERE mem.id = NEW.folder_id
          )
        BEGIN
          INSERT INTO sync_outbox(entity, rowid_ref, op, uid) VALUES ('note', NEW.id, 'upsert', NULL)
            ON CONFLICT(entity, rowid_ref) DO UPDATE SET op = 'upsert';
        END;

        /* 移入「AI 记忆」子树（folder_id 从普通文件夹变成记忆文件夹或其子文件夹）：
           笔记退出同步范围——若它曾同步过（sync_uid 非空），发 delete + 墓碑清掉云端副本；
           本地笔记保留。移出（记忆 → 普通）由 upd 重新标脏 upsert（引擎在 build 时清墓碑、
           把 sync_updated_at 提到墓碑之后，保证 LWW 能覆盖云端墓碑）。 */
        CREATE TRIGGER trg_note_sync_leave AFTER UPDATE OF folder_id ON notes
        WHEN OLD.kind = 'text' AND OLD.sync_uid IS NOT NULL AND NOT EXISTS (SELECT 1 FROM sync_guard)
          AND NOT EXISTS (
            WITH RECURSIVE mem(id) AS (
              SELECT id FROM note_folders WHERE builtin = 1 AND name = 'AI 记忆'
              UNION ALL
              SELECT f.id FROM note_folders f JOIN mem ON f.parent_id = mem.id
            ) SELECT 1 FROM mem WHERE mem.id = OLD.folder_id
          )
          AND EXISTS (
            WITH RECURSIVE mem(id) AS (
              SELECT id FROM note_folders WHERE builtin = 1 AND name = 'AI 记忆'
              UNION ALL
              SELECT f.id FROM note_folders f JOIN mem ON f.parent_id = mem.id
            ) SELECT 1 FROM mem WHERE mem.id = NEW.folder_id
          )
        BEGIN
          INSERT INTO sync_outbox(entity, rowid_ref, op, uid) VALUES ('note', OLD.id, 'delete', OLD.sync_uid)
            ON CONFLICT(entity, rowid_ref) DO UPDATE SET op = 'delete', uid = excluded.uid;
          INSERT OR REPLACE INTO sync_tombstones(entity, uid, deleted_at_ms)
            SELECT 'note', OLD.sync_uid, CAST(ROUND((julianday('now') - 2440587.5) * 86400000) AS INTEGER);
          DELETE FROM sync_schema_rev WHERE entity = 'note' AND uid = OLD.sync_uid;
        END;

        /* text → sheet：这条笔记退出了同步范围，当成删除发墓碑（已上过云的才需要）。
           与书签 web → app 同一口径（见 trg_bookmark_sync_retire）。 */
        CREATE TRIGGER trg_note_sync_retire AFTER UPDATE OF kind ON notes
        WHEN OLD.kind = 'text' AND NEW.kind <> 'text' AND NOT EXISTS (SELECT 1 FROM sync_guard)
        BEGIN
          INSERT INTO sync_outbox(entity, rowid_ref, op, uid) VALUES ('note', OLD.id, 'delete', OLD.sync_uid)
            ON CONFLICT(entity, rowid_ref) DO UPDATE SET op = 'delete', uid = excluded.uid;
          INSERT OR REPLACE INTO sync_tombstones(entity, uid, deleted_at_ms)
            SELECT 'note', OLD.sync_uid, CAST(ROUND((julianday('now') - 2440587.5) * 86400000) AS INTEGER)
            WHERE OLD.sync_uid IS NOT NULL;
          DELETE FROM sync_schema_rev
            WHERE entity = 'note' AND uid = OLD.sync_uid AND OLD.sync_uid IS NOT NULL;
        END;

        CREATE TRIGGER trg_note_sync_ts AFTER UPDATE OF title, content, created_at, updated_at, folder_id, source_url, deleted_at, icon, sort_order ON notes
        WHEN NOT EXISTS (SELECT 1 FROM sync_guard)
        BEGIN
          UPDATE notes
             SET sync_updated_at = MAX(CAST(ROUND((julianday('now') - 2440587.5) * 86400000) AS INTEGER),
                                       COALESCE(OLD.sync_updated_at, 0) + 1)
           WHERE id = NEW.id;
        END;

        CREATE TRIGGER trg_note_sync_del AFTER DELETE ON notes
        WHEN NOT EXISTS (SELECT 1 FROM sync_guard)
        BEGIN
          INSERT INTO sync_outbox(entity, rowid_ref, op, uid)
            SELECT 'note', OLD.id, 'delete', OLD.sync_uid
            WHERE OLD.kind = 'text'
            ON CONFLICT(entity, rowid_ref) DO UPDATE SET op = 'delete', uid = excluded.uid;
          INSERT OR REPLACE INTO sync_tombstones(entity, uid, deleted_at_ms)
            SELECT 'note', OLD.sync_uid, CAST(ROUND((julianday('now') - 2440587.5) * 86400000) AS INTEGER)
            WHERE OLD.kind = 'text' AND OLD.sync_uid IS NOT NULL;
          DELETE FROM sync_schema_rev
            WHERE entity = 'note' AND uid = OLD.sync_uid AND OLD.kind = 'text' AND OLD.sync_uid IS NOT NULL;
        END;

        /* ---- 提示词（同步实体名 prompt，业务表 snippets）----
           snippets 没有 deleted_at 列：删除一律是硬删 + 墓碑，与 todos 同口径。
           copy_count / last_copied_at 是本机统计、不在载荷里：`AFTER UPDATE OF` 的列清单
           不含它们，record_copy 再频繁也**不会**推戳、不会进 outbox（旧实现每次复制都
           推一条内容完全相同的载荷，还会把戳推到手机编辑之后）。 */
        CREATE TRIGGER trg_prompt_sync_ins AFTER INSERT ON snippets
        WHEN NOT EXISTS (SELECT 1 FROM sync_guard)
        BEGIN
          INSERT INTO sync_outbox(entity, rowid_ref, op, uid) VALUES ('prompt', NEW.id, 'upsert', NULL)
            ON CONFLICT(entity, rowid_ref) DO UPDATE SET op = 'upsert';
        END;

        CREATE TRIGGER trg_prompt_sync_upd AFTER UPDATE OF title, content, tags, is_pinned, created_at, updated_at ON snippets
        WHEN NOT EXISTS (SELECT 1 FROM sync_guard)
        BEGIN
          INSERT INTO sync_outbox(entity, rowid_ref, op, uid) VALUES ('prompt', NEW.id, 'upsert', NULL)
            ON CONFLICT(entity, rowid_ref) DO UPDATE SET op = 'upsert';
        END;

        CREATE TRIGGER trg_prompt_sync_ts AFTER UPDATE OF title, content, tags, is_pinned, created_at, updated_at ON snippets
        WHEN NOT EXISTS (SELECT 1 FROM sync_guard)
        BEGIN
          UPDATE snippets
             SET sync_updated_at = MAX(CAST(ROUND((julianday('now') - 2440587.5) * 86400000) AS INTEGER),
                                       COALESCE(OLD.sync_updated_at, 0) + 1)
           WHERE id = NEW.id;
        END;

        CREATE TRIGGER trg_prompt_sync_del AFTER DELETE ON snippets
        WHEN NOT EXISTS (SELECT 1 FROM sync_guard)
        BEGIN
          INSERT INTO sync_outbox(entity, rowid_ref, op, uid) VALUES ('prompt', OLD.id, 'delete', OLD.sync_uid)
            ON CONFLICT(entity, rowid_ref) DO UPDATE SET op = 'delete', uid = excluded.uid;
          INSERT OR REPLACE INTO sync_tombstones(entity, uid, deleted_at_ms)
            SELECT 'prompt', OLD.sync_uid, CAST(ROUND((julianday('now') - 2440587.5) * 86400000) AS INTEGER)
            WHERE OLD.sync_uid IS NOT NULL;
          DELETE FROM sync_schema_rev
            WHERE entity = 'prompt' AND uid = OLD.sync_uid AND OLD.sync_uid IS NOT NULL;
        END;

        /* 书签同步（实体名 bookmark，业务表 resources 里 kind=web 的行）。
           只有 web 参与：resources 同时装 app / file，小程序书签只对应网页；
           非 web 行全程不进 outbox（触发器 WHEN 条件掐掉）。
           UPDATE 时如果 kind 从 web 改成别的，要当成删除（发墓碑）。
           icon / args / zone_id / last_launched_at / sort_order / remark / is_command / allow_multi
           是本机布局与展示属性、不在载荷里，不在列清单内。 */
        CREATE TRIGGER trg_bookmark_sync_ins AFTER INSERT ON resources
        WHEN NEW.kind = 'web' AND NOT EXISTS (SELECT 1 FROM sync_guard)
        BEGIN
          INSERT INTO sync_outbox(entity, rowid_ref, op, uid) VALUES ('bookmark', NEW.id, 'upsert', NULL)
            ON CONFLICT(entity, rowid_ref) DO UPDATE SET op = 'upsert';
        END;

        /* UPDATE 分两个触发器，各自的 kind 判定必须写在 WHEN 上。
           ⚠️ 踩过的坑：曾想用一个触发器 + 语句级 `WHERE NEW.kind='web'`，但那个 WHERE
           是 ON CONFLICT DO UPDATE 的分支条件——不冲突时 INSERT 照常执行，
           于是 app/file 的更新也被写进了 bookmark 的 outbox（测试逮到了）。
           条件放 WHEN 里才是「整个触发器是否触发」。 */

        /* web → web：普通的内容更新 */
        CREATE TRIGGER trg_bookmark_sync_upd AFTER UPDATE OF name, target, category, description, created_at, updated_at ON resources
        WHEN NEW.kind = 'web' AND NOT EXISTS (SELECT 1 FROM sync_guard)
        BEGIN
          INSERT INTO sync_outbox(entity, rowid_ref, op, uid) VALUES ('bookmark', NEW.id, 'upsert', NULL)
            ON CONFLICT(entity, rowid_ref) DO UPDATE SET op = 'upsert';
        END;

        /* web → 非 web：这个书签没了，发墓碑（已上过云的才需要） */
        CREATE TRIGGER trg_bookmark_sync_retire AFTER UPDATE OF kind ON resources
        WHEN OLD.kind = 'web' AND NEW.kind <> 'web' AND NOT EXISTS (SELECT 1 FROM sync_guard)
        BEGIN
          INSERT INTO sync_outbox(entity, rowid_ref, op, uid) VALUES ('bookmark', OLD.id, 'delete', OLD.sync_uid)
            ON CONFLICT(entity, rowid_ref) DO UPDATE SET op = 'delete', uid = excluded.uid;
          INSERT OR REPLACE INTO sync_tombstones(entity, uid, deleted_at_ms)
            SELECT 'bookmark', OLD.sync_uid, CAST(ROUND((julianday('now') - 2440587.5) * 86400000) AS INTEGER)
            WHERE OLD.sync_uid IS NOT NULL;
          DELETE FROM sync_schema_rev
            WHERE entity = 'bookmark' AND uid = OLD.sync_uid AND OLD.sync_uid IS NOT NULL;
        END;

        CREATE TRIGGER trg_bookmark_sync_ts AFTER UPDATE OF name, target, category, description, created_at, updated_at ON resources
        WHEN NOT EXISTS (SELECT 1 FROM sync_guard)
        BEGIN
          UPDATE resources
             SET sync_updated_at = MAX(CAST(ROUND((julianday('now') - 2440587.5) * 86400000) AS INTEGER),
                                       COALESCE(OLD.sync_updated_at, 0) + 1)
           WHERE id = NEW.id;
        END;

        CREATE TRIGGER trg_bookmark_sync_del AFTER DELETE ON resources
        WHEN NOT EXISTS (SELECT 1 FROM sync_guard)
        BEGIN
          INSERT INTO sync_outbox(entity, rowid_ref, op, uid)
            SELECT 'bookmark', OLD.id, 'delete', OLD.sync_uid
            WHERE OLD.kind = 'web'
            ON CONFLICT(entity, rowid_ref) DO UPDATE SET op = 'delete', uid = excluded.uid;
          INSERT OR REPLACE INTO sync_tombstones(entity, uid, deleted_at_ms)
            SELECT 'bookmark', OLD.sync_uid, CAST(ROUND((julianday('now') - 2440587.5) * 86400000) AS INTEGER)
            WHERE OLD.kind = 'web' AND OLD.sync_uid IS NOT NULL;
          DELETE FROM sync_schema_rev
            WHERE entity = 'bookmark' AND uid = OLD.sync_uid AND OLD.kind = 'web' AND OLD.sync_uid IS NOT NULL;
        END;

        /* ---- 标签与文件夹：把「只改附属表」也算成父行的改动 ----
           todo_tag_links / note_tags / todo_tags / tags / note_folders 都不在 ENTITIES 里
           （标签是父行载荷里的快照，文件夹在笔记载荷里是一个路径字符串），
           所以父行不被 UPDATE 时脏追踪触发器根本不触发。

           实测（2026-12-06）：`set_note_tags` / `set_todo_tags` / 改标签名 / 改文件夹名
           之后 outbox 都是 0 条。待办标签此前「碰巧」能同步，只是因为 TodoEditDialog
           保存时顺带写了 description / pinned / repeat / 排期，父行被更新才捎上快照
           —— 光打标签不动别的就丢。

           修法：附属表变更时显式给父行标脏——**直接 INSERT outbox + 推进 sync_updated_at**。
           （旧实现是 `UPDATE 父表 SET sync_updated_at = NULL` 借父行的 UPDATE 触发器捎带标脏
           并推进戳；2026-12-21 起父行 UPDATE 触发器改成 `AFTER UPDATE OF <同步列>`，只改
           sync_updated_at 不再触发它们，必须自己写 outbox。直接写的好处是时间戳显式、
           不依赖触发器之间的连锁。）
           只标 `sync_uid IS NOT NULL` 的父行：还没拿到 uid 的行从没上过云，首推会整份推，
           不需要在这里标（现有测试 tag_changes_mark_parent_dirty 等按此口径断言条数）。

           ⚠️ todo_attachments **刻意不在其中**：todo 载荷里没有任何附件字段、
           附件图片也不走 assets 通道，标脏只会推出一条内容没变的空载荷。
           真要支持得先给载荷加 x.attachments 并接资产通道，是独立特性。 */
        DROP TRIGGER IF EXISTS trg_todo_tag_sync_ins;
        DROP TRIGGER IF EXISTS trg_todo_tag_sync_del;
        DROP TRIGGER IF EXISTS trg_note_tag_sync_ins;
        DROP TRIGGER IF EXISTS trg_note_tag_sync_del;
        DROP TRIGGER IF EXISTS trg_todo_tag_sync_upd;
        DROP TRIGGER IF EXISTS trg_note_tag_sync_upd;
        /* 这两条 DROP 是**清理历史残留**：曾经建过附件标脏触发器（后来确认待办载荷
           里没有附件字段、属于误加，已移除）。老安装的库里它们还在，必须删掉——
           否则「加一张待办图片」仍会推一条空载荷，白白让对端以为这条待办刚改过。
           新库上这两条 DROP 是空操作。 */
        DROP TRIGGER IF EXISTS trg_todo_att_sync_ins;
        DROP TRIGGER IF EXISTS trg_todo_att_sync_del;
        DROP TRIGGER IF EXISTS trg_note_folder_sync_upd;

        /* 待办标签关联新增/删除 → 父待办标脏。 */
        CREATE TRIGGER trg_todo_tag_sync_ins AFTER INSERT ON todo_tag_links
        WHEN NOT EXISTS (SELECT 1 FROM sync_guard)
        BEGIN
          INSERT INTO sync_outbox (entity, rowid_ref, op, uid)
            SELECT 'todo', t.id, 'upsert', t.sync_uid FROM todos t
             WHERE t.id = NEW.todo_id AND t.sync_uid IS NOT NULL
             ON CONFLICT(entity, rowid_ref) DO UPDATE SET op = 'upsert';
          UPDATE todos
             SET sync_updated_at = MAX(CAST(ROUND((julianday('now') - 2440587.5) * 86400000) AS INTEGER),
                                       COALESCE(sync_updated_at, 0) + 1)
           WHERE id = NEW.todo_id AND sync_uid IS NOT NULL;
        END;

        CREATE TRIGGER trg_todo_tag_sync_del AFTER DELETE ON todo_tag_links
        WHEN NOT EXISTS (SELECT 1 FROM sync_guard)
        BEGIN
          INSERT INTO sync_outbox (entity, rowid_ref, op, uid)
            SELECT 'todo', t.id, 'upsert', t.sync_uid FROM todos t
             WHERE t.id = OLD.todo_id AND t.sync_uid IS NOT NULL
             ON CONFLICT(entity, rowid_ref) DO UPDATE SET op = 'upsert';
          UPDATE todos
             SET sync_updated_at = MAX(CAST(ROUND((julianday('now') - 2440587.5) * 86400000) AS INTEGER),
                                       COALESCE(sync_updated_at, 0) + 1)
           WHERE id = OLD.todo_id AND sync_uid IS NOT NULL;
        END;

        /* 标签**改名/改色**也要重推父行：待办载荷里的标签是 {name,color} 快照，
           标签表被 UPDATE 时关联表毫无动静，父行不会标脏 —— 对端就永远看到旧名字
           （实测：改完 outbox 是 0 条）。按关联找出所有挂着它的父行逐个标脏。 */
        CREATE TRIGGER trg_todo_tag_sync_upd AFTER UPDATE ON todo_tags
        WHEN NOT EXISTS (SELECT 1 FROM sync_guard)
        BEGIN
          INSERT INTO sync_outbox (entity, rowid_ref, op, uid)
            SELECT 'todo', t.id, 'upsert', t.sync_uid FROM todos t
             WHERE t.sync_uid IS NOT NULL
               AND t.id IN (SELECT todo_id FROM todo_tag_links WHERE tag_id = NEW.id)
             ON CONFLICT(entity, rowid_ref) DO UPDATE SET op = 'upsert';
          UPDATE todos
             SET sync_updated_at = MAX(CAST(ROUND((julianday('now') - 2440587.5) * 86400000) AS INTEGER),
                                       COALESCE(sync_updated_at, 0) + 1)
           WHERE sync_uid IS NOT NULL
             AND id IN (SELECT todo_id FROM todo_tag_links WHERE tag_id = NEW.id);
        END;

        CREATE TRIGGER trg_note_tag_sync_upd AFTER UPDATE ON tags
        WHEN NOT EXISTS (SELECT 1 FROM sync_guard)
        BEGIN
          INSERT INTO sync_outbox (entity, rowid_ref, op, uid)
            SELECT 'note', n.id, 'upsert', n.sync_uid FROM notes n
             WHERE n.sync_uid IS NOT NULL AND n.kind = 'text'
               AND n.id IN (SELECT note_id FROM note_tags WHERE tag_id = NEW.id)
               AND NOT EXISTS (
                 WITH RECURSIVE mem(id) AS (
                   SELECT id FROM note_folders WHERE builtin = 1 AND name = 'AI 记忆'
                   UNION ALL
                   SELECT f.id FROM note_folders f JOIN mem ON f.parent_id = mem.id
                 ) SELECT 1 FROM mem WHERE mem.id = n.folder_id
               )
             ON CONFLICT(entity, rowid_ref) DO UPDATE SET op = 'upsert';
          UPDATE notes
             SET sync_updated_at = MAX(CAST(ROUND((julianday('now') - 2440587.5) * 86400000) AS INTEGER),
                                       COALESCE(sync_updated_at, 0) + 1)
           WHERE sync_uid IS NOT NULL
             AND kind = 'text'
             AND id IN (SELECT note_id FROM note_tags WHERE tag_id = NEW.id)
             AND NOT EXISTS (
               WITH RECURSIVE mem(id) AS (
                 SELECT id FROM note_folders WHERE builtin = 1 AND name = 'AI 记忆'
                 UNION ALL
                 SELECT f.id FROM note_folders f JOIN mem ON f.parent_id = mem.id
               ) SELECT 1 FROM mem WHERE mem.id = notes.folder_id
             );
        END;

        CREATE TRIGGER trg_note_tag_sync_ins AFTER INSERT ON note_tags
        WHEN NOT EXISTS (SELECT 1 FROM sync_guard)
        BEGIN
          INSERT INTO sync_outbox (entity, rowid_ref, op, uid)
            SELECT 'note', n.id, 'upsert', n.sync_uid FROM notes n
             WHERE n.id = NEW.note_id AND n.sync_uid IS NOT NULL AND n.kind = 'text'
               AND NOT EXISTS (
                 WITH RECURSIVE mem(id) AS (
                   SELECT id FROM note_folders WHERE builtin = 1 AND name = 'AI 记忆'
                   UNION ALL
                   SELECT f.id FROM note_folders f JOIN mem ON f.parent_id = mem.id
                 ) SELECT 1 FROM mem WHERE mem.id = n.folder_id
               )
             ON CONFLICT(entity, rowid_ref) DO UPDATE SET op = 'upsert';
          UPDATE notes
             SET sync_updated_at = MAX(CAST(ROUND((julianday('now') - 2440587.5) * 86400000) AS INTEGER),
                                       COALESCE(sync_updated_at, 0) + 1)
           WHERE id = NEW.note_id AND sync_uid IS NOT NULL AND kind = 'text'
             AND NOT EXISTS (
               WITH RECURSIVE mem(id) AS (
                 SELECT id FROM note_folders WHERE builtin = 1 AND name = 'AI 记忆'
                 UNION ALL
                 SELECT f.id FROM note_folders f JOIN mem ON f.parent_id = mem.id
               ) SELECT 1 FROM mem WHERE mem.id = notes.folder_id
             );
        END;

        CREATE TRIGGER trg_note_tag_sync_del AFTER DELETE ON note_tags
        WHEN NOT EXISTS (SELECT 1 FROM sync_guard)
        BEGIN
          INSERT INTO sync_outbox (entity, rowid_ref, op, uid)
            SELECT 'note', n.id, 'upsert', n.sync_uid FROM notes n
             WHERE n.id = OLD.note_id AND n.sync_uid IS NOT NULL AND n.kind = 'text'
               AND NOT EXISTS (
                 WITH RECURSIVE mem(id) AS (
                   SELECT id FROM note_folders WHERE builtin = 1 AND name = 'AI 记忆'
                   UNION ALL
                   SELECT f.id FROM note_folders f JOIN mem ON f.parent_id = mem.id
                 ) SELECT 1 FROM mem WHERE mem.id = n.folder_id
               )
             ON CONFLICT(entity, rowid_ref) DO UPDATE SET op = 'upsert';
          UPDATE notes
             SET sync_updated_at = MAX(CAST(ROUND((julianday('now') - 2440587.5) * 86400000) AS INTEGER),
                                       COALESCE(sync_updated_at, 0) + 1)
           WHERE id = OLD.note_id AND sync_uid IS NOT NULL AND kind = 'text'
             AND NOT EXISTS (
               WITH RECURSIVE mem(id) AS (
                 SELECT id FROM note_folders WHERE builtin = 1 AND name = 'AI 记忆'
                 UNION ALL
                 SELECT f.id FROM note_folders f JOIN mem ON f.parent_id = mem.id
               ) SELECT 1 FROM mem WHERE mem.id = notes.folder_id
             );
        END;

        /* 文件夹改名/移动 → 其下所有笔记标脏。
           笔记载荷里 folder 是一个**路径字符串**（`工作/项目`，由 map::folder_path_of
           逐级拼出来），所以目录改名等价于「这些笔记的 folder 字段变了」。
           而 repo::note_folder::rename 只 UPDATE note_folders 一行、不碰 notes，
           实测改完 outbox 是 0 条：载荷里的路径明明已经变了，对端却永远收不到
           ——两边文件夹树从此对不上。
           改名与移动（parent_id 变化）都要标，所以用 UPDATE OF 同时覆盖两列。
           路径是逐级拼出来的，**嵌套子文件夹下的笔记路径也跟着变**，所以按路径前缀
           递归找全部后代文件夹（旧实现只标直接子笔记）。 */
        CREATE TRIGGER trg_note_folder_sync_upd AFTER UPDATE OF name, parent_id ON note_folders
        WHEN NOT EXISTS (SELECT 1 FROM sync_guard)
        BEGIN
          INSERT INTO sync_outbox (entity, rowid_ref, op, uid)
            SELECT 'note', n.id, 'upsert', n.sync_uid FROM notes n
             WHERE n.sync_uid IS NOT NULL AND n.kind = 'text'
               AND n.folder_id IN (
                 WITH RECURSIVE sub(id) AS (
                   SELECT NEW.id
                   UNION ALL
                   SELECT f.id FROM note_folders f JOIN sub s ON f.parent_id = s.id
                 )
                 SELECT id FROM sub
               )
             ON CONFLICT(entity, rowid_ref) DO UPDATE SET op = 'upsert';
          UPDATE notes
             SET sync_updated_at = MAX(CAST(ROUND((julianday('now') - 2440587.5) * 86400000) AS INTEGER),
                                       COALESCE(sync_updated_at, 0) + 1)
           WHERE sync_uid IS NOT NULL
             AND kind = 'text'
             AND folder_id IN (
               WITH RECURSIVE sub(id) AS (
                 SELECT NEW.id
                 UNION ALL
                 SELECT f.id FROM note_folders f JOIN sub s ON f.parent_id = s.id
               )
               SELECT id FROM sub
             );
        END;

        /* ⚠️ 待办附件**不加**标脏触发器。
           todo_attachments 与 notes 的图片不同：note 的图片写在正文 Markdown 里（随
           fields.content 走），而 todo 载荷（map.rs::todo_payload）里**没有任何附件字段**，
           图片也不走 assets 通道（assets.rs 的引用来源只有 notes.content 与保留清单）。
           所以「加一张待办图片 → 标脏父待办」只会推出一条附件信息完全没变的载荷，
           纯属浪费流量，还会让对端误以为这条待办「刚改过」。
           待办附件是协议 §12 明确排除的本机数据；真要支持得先给载荷加 x.attachments
           并接上资产通道，那是独立特性，不是补个触发器能解决的。 */
        ",
    )?;

    // 老数据回填：sync_uid 发 ULID（首次启动一次性；新行由引擎惰性回填）。
    // sync_updated_at 取 updated_at 解析出的 ms，保证首推的 LWW 时间与本地展示一致。
    // 回填必须用 guard 静默执行——它不是"改动"，触发全量推送的初始同步由引擎用 meta 标记显式发起。
    //
    // ⚠️ 整段必须在**同一个事务**里：中途任何一步失败，事务回滚会把 guard 行一起带走。
    // 旧实现逐句 `?` 且不在事务内，启动过程中出错/被杀就会永久留下 sync_guard 行——
    // 之后所有脏追踪触发器一律静默，云同步彻底不工作且没有任何报错。
    let tx = conn.unchecked_transaction()?;
    tx.execute("INSERT INTO sync_guard (on_) VALUES (1)", [])?;
    let need_uid = |conn: &Connection, table: &str| -> Result<Vec<i64>> {
        let mut stmt = conn.prepare(&format!("SELECT id FROM {table} WHERE sync_uid IS NULL ORDER BY id"))?;
        let rows = stmt.query_map([], |r| r.get::<_, i64>(0))?;
        rows.collect()
    };
    for table in ["todos", "notes", "snippets", "resources"] {
        for id in need_uid(&tx, table)? {
            let uid = ulid::Ulid::new().to_string();
            tx.execute(&format!("UPDATE {table} SET sync_uid = ? WHERE id = ?"), [uid, id.to_string()])?;
        }
        let ts_rows: Vec<(i64, String)> = {
            let mut stmt = tx.prepare(&format!(
                "SELECT id, updated_at FROM {table} WHERE sync_updated_at IS NULL ORDER BY id"
            ))?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
            rows.collect::<rusqlite::Result<Vec<(i64, String)>>>()?
        };
        for (id, updated_at) in ts_rows {
            let ms = parse_local_ts_ms(&updated_at).unwrap_or_else(|| chrono::Utc::now().timestamp_millis());
            tx.execute(
                &format!("UPDATE {table} SET sync_updated_at = ? WHERE id = ?"),
                rusqlite::params![ms, id],
            )?;
        }
    }
    tx.execute_batch(
        "
        CREATE UNIQUE INDEX IF NOT EXISTS idx_todos_sync_uid ON todos(sync_uid) WHERE sync_uid IS NOT NULL;
        CREATE UNIQUE INDEX IF NOT EXISTS idx_notes_sync_uid ON notes(sync_uid) WHERE sync_uid IS NOT NULL;
        CREATE UNIQUE INDEX IF NOT EXISTS idx_snippets_sync_uid ON snippets(sync_uid) WHERE sync_uid IS NOT NULL;
        CREATE UNIQUE INDEX IF NOT EXISTS idx_resources_sync_uid ON resources(sync_uid) WHERE sync_uid IS NOT NULL;
        CREATE INDEX IF NOT EXISTS idx_sync_outbox_entity ON sync_outbox(entity, rowid_ref);
        ",
    )?;
    // 「AI 记忆」文件夹里的笔记不参与云同步（2027-01-01 用户要求）：升级时把可能已上云的记忆笔记
    // 从云端清掉——给每条记忆笔记写 delete outbox + 墓碑，下次同步推送删除（本地笔记保留）。
    // 用 sync_meta 标记只做一次；从未配对过同步（无 space_id）的库云端没有副本，跳过清理。
    let cleaned: Option<String> = tx
        .query_row(
            "SELECT v FROM sync_meta WHERE k = 'note_memory_excluded_v1'",
            [],
            |r| r.get(0),
        )
        .ok();
    if cleaned.is_none() {
        let paired: bool = tx
            .query_row("SELECT 1 FROM sync_meta WHERE k = 'space_id'", [], |_| Ok(()))
            .is_ok();
        if paired {
            let now_ms = chrono::Utc::now().timestamp_millis();
            let mem_notes: Vec<(i64, String)> = {
                let mut stmt = tx.prepare(
                    "SELECT n.id, n.sync_uid FROM notes n
                      WHERE n.kind = 'text' AND n.sync_uid IS NOT NULL
                        AND EXISTS (
                          WITH RECURSIVE mem(id) AS (
                            SELECT id FROM note_folders WHERE builtin = 1 AND name = 'AI 记忆'
                            UNION ALL
                            SELECT f.id FROM note_folders f JOIN mem ON f.parent_id = mem.id
                          ) SELECT 1 FROM mem WHERE mem.id = n.folder_id
                        )",
                )?;
                let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
                rows.collect::<rusqlite::Result<Vec<_>>>()?
            };
            for (id, uid) in mem_notes {
                tx.execute(
                    "INSERT INTO sync_outbox(entity, rowid_ref, op, uid) VALUES ('note', ?1, 'delete', ?2)
                     ON CONFLICT(entity, rowid_ref) DO UPDATE SET op = 'delete', uid = excluded.uid",
                    rusqlite::params![id, uid],
                )?;
                tx.execute(
                    "INSERT OR REPLACE INTO sync_tombstones(entity, uid, deleted_at_ms) VALUES ('note', ?1, ?2)",
                    rusqlite::params![uid, now_ms],
                )?;
                tx.execute(
                    "DELETE FROM sync_schema_rev WHERE entity = 'note' AND uid = ?1",
                    rusqlite::params![uid],
                )?;
            }
        }
        tx.execute(
            "INSERT INTO sync_meta(k, v) VALUES ('note_memory_excluded_v1', '1')",
            [],
        )?;
    }
    tx.execute("DELETE FROM sync_guard", [])?;
    tx.commit()?;

    Ok(())
}

/// 解析桌面库的时间戳（repo::now 的 UTC `%Y-%m-%d %H:%M:%S%.6f`）为毫秒；解析失败返回 None
pub fn parse_local_ts_ms(s: &str) -> Option<i64> {
    chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S%.f")
        .ok()
        .map(|t| t.and_utc().timestamp_millis())
}

/// ms → 桌面库时间戳文本（UTC，与 repo::now 同格式）
pub fn format_local_ts_ms(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .unwrap_or_else(|| chrono::Utc::now())
        .format("%Y-%m-%d %H:%M:%S%.6f")
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::params;

    // ---- 四象限迁移回填启发式（Q9-A 定案口径）----

    #[test]
    fn backfill_quadrant_maps_priority_and_due() {
        let now: i64 = 1_800_000_000_000;
        let day: i64 = 24 * 60 * 60 * 1000;
        // priority 语义：普通→不重要的灰档；有近期截止才升「不重要紧急」
        assert_eq!(backfill_quadrant(0, None, now), 4);
        assert_eq!(backfill_quadrant(0, Some(now + 10 * day), now), 4, "截止还有 10 天不算紧急");
        assert_eq!(backfill_quadrant(0, Some(now + 3 * day), now), 3, "恰好 3 天算紧急");
        assert_eq!(backfill_quadrant(0, Some(now - day), now), 3, "已逾期算紧急");
        // 重要/紧急档都是「重要」侧；紧急且有近期截止 → 重要紧急
        assert_eq!(backfill_quadrant(1, None, now), 2);
        assert_eq!(backfill_quadrant(2, Some(now + day), now), 1);
        assert_eq!(backfill_quadrant(1, Some(now + day), now), 1);
        // 越界 priority 按「不重要」处理，与 priority_to_quadrant 的兜底口径一致
        assert_eq!(backfill_quadrant(9, None, now), 4);
    }

    #[test]
    fn todos_fresh_schema_has_quadrant_default_4() {
        let conn = init_in_memory().unwrap();
        conn.execute("INSERT INTO todos (title) VALUES ('默认象限')", []).unwrap();
        let q: i64 = conn
            .query_row("SELECT quadrant FROM todos WHERE title = '默认象限'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(q, 4);
    }

    // ---- 云同步触发器（docs/sync-protocol.md §8.2）----

    fn outbox_count(conn: &Connection) -> i64 {
        conn.query_row("SELECT COUNT(*) FROM sync_outbox", [], |r| r.get(0)).unwrap()
    }

    fn todo_uid(conn: &Connection, id: i64) -> Option<String> {
        conn.query_row("SELECT sync_uid FROM todos WHERE id = ?1", params![id], |r| r.get(0))
            .unwrap()
    }

    #[test]
    fn sync_insert_marks_outbox_and_backfill_stays_quiet() {
        let conn = init_in_memory().unwrap();
        // 回填后 outbox 必须是空的（老数据静默获得 uid；初始全量推送由引擎显式发起）
        let n: i64 = conn.query_row("SELECT COUNT(*) FROM todos", [], |r| r.get(0)).unwrap();
        if n > 0 {
            assert_eq!(outbox_count(&conn), 0, "回填不得触发 outbox");
        }

        conn.execute("INSERT INTO todos (title) VALUES ('买牛奶')", []).unwrap();
        let id: i64 = conn.last_insert_rowid();
        assert!(todo_uid(&conn, id).is_none(), "新行 uid 由引擎惰性回填");
        assert_eq!(outbox_count(&conn), 1, "新行必须进 outbox");

        // 更新：仍是一条 upsert（收敛，不堆事件）；sync_updated_at 被触发器单调解析
        conn.execute("UPDATE todos SET title = '买牛奶 x2' WHERE id = ?1", params![id]).unwrap();
        assert_eq!(outbox_count(&conn), 1, "重复更新收敛为一条");
        let ts: i64 = conn
            .query_row("SELECT sync_updated_at FROM todos WHERE id = ?1", params![id], |r| r.get(0))
            .unwrap();
        assert!(ts > 0, "sync_updated_at 必须被触发器写入");

        // 再次更新：单调 +1（时钟回拨也不能倒退）
        conn.execute("UPDATE todos SET done = 1 WHERE id = ?1", params![id]).unwrap();
        let ts2: i64 = conn
            .query_row("SELECT sync_updated_at FROM todos WHERE id = ?1", params![id], |r| r.get(0))
            .unwrap();
        assert!(ts2 > ts, "sync_updated_at 必须严格单调");
    }

    #[test]
    fn sync_delete_writes_tombstone_only_for_synced_rows() {
        let conn = init_in_memory().unwrap();
        conn.execute("INSERT INTO todos (title) VALUES ('已同步过的')", []).unwrap();
        let id: i64 = conn.last_insert_rowid();
        conn.execute("UPDATE todos SET sync_uid = '01ARZ3NDEKTSV4RRFFQ69G5FAV' WHERE id = ?1", params![id])
            .unwrap();

        conn.execute("INSERT INTO todos (title) VALUES ('从没上过云的')", []).unwrap();
        let fresh_id: i64 = conn.last_insert_rowid();

        conn.execute("DELETE FROM todos WHERE id = ?1", params![id]).unwrap();
        conn.execute("DELETE FROM todos WHERE id = ?1", params![fresh_id]).unwrap();

        let tombs: i64 = conn
            .query_row("SELECT COUNT(*) FROM sync_tombstones", [], |r| r.get(0))
            .unwrap();
        assert_eq!(tombs, 1, "只有上过云的行才留墓碑");
        let op: String = conn
            .query_row("SELECT op FROM sync_outbox WHERE rowid_ref = ?1 AND entity='todo'", params![id], |r| r.get(0))
            .unwrap();
        assert_eq!(op, "delete", "outbox op 收敛为 delete");
    }

    #[test]
    fn sync_cascade_delete_tombstones_children() {
        let conn = init_in_memory().unwrap();
        conn.execute("INSERT INTO todos (title) VALUES ('父')", []).unwrap();
        let parent: i64 = conn.last_insert_rowid();
        conn.execute("INSERT INTO todos (title, parent_id) VALUES ('子', ?1)", params![parent]).unwrap();
        let child: i64 = conn.last_insert_rowid();
        // 给父子都发 uid（模拟已同步）
        conn.execute("UPDATE todos SET sync_uid = '01ARZ3NDEKTSV4RRFFQ69G5FAV' WHERE id = ?1", params![parent])
            .unwrap();
        conn.execute("UPDATE todos SET sync_uid = '01ARZ3NDEKTSV4RRFFQ69G5FAW' WHERE id = ?1", params![child])
            .unwrap();

        conn.execute("DELETE FROM todos WHERE id = ?1", params![parent]).unwrap();

        let tombs: i64 = conn
            .query_row("SELECT COUNT(*) FROM sync_tombstones", [], |r| r.get(0))
            .unwrap();
        assert_eq!(tombs, 2, "级联删除的子待办也必须留墓碑（recursive_triggers=ON）");
    }

    #[test]
    fn sync_guard_silences_triggers() {
        let conn = init_in_memory().unwrap();
        conn.execute("INSERT INTO todos (title) VALUES ('远端来的')", []).unwrap();
        let before = outbox_count(&conn);
        conn.execute("INSERT INTO sync_guard (on_) VALUES (1)", []).unwrap();
        conn.execute("UPDATE todos SET title = '远端应用' WHERE title = '远端来的'", []).unwrap();
        conn.execute("DELETE FROM sync_guard", []).unwrap();
        assert_eq!(outbox_count(&conn), before, "guard 期间不得进 outbox");
        let ts: Option<i64> = conn
            .query_row("SELECT sync_updated_at FROM todos WHERE title = '远端应用'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(ts, None, "guard 期间 sync_updated_at 保持 NULL（远端应用时才写远端值）");
    }

    /// 戳必须是真实毫秒：同一秒内连续两次 UPDATE 也要严格递增，且差值远小于 1 秒。
    /// 旧的 `strftime('%s','now')*1000` 实现下两次戳要么相等、要么正好差 1000——两条断言
    /// 都过不去；那正是「手机在同一秒内的完成被桌面判旧静默跳过」的根因之一。
    #[test]
    fn sync_stamp_is_millisecond_precision() {
        let conn = init_in_memory().unwrap();
        conn.execute("INSERT INTO todos (title) VALUES ('毫秒')", []).unwrap();
        let id = conn.last_insert_rowid();
        let stamp = |conn: &Connection| -> i64 {
            conn.query_row("SELECT sync_updated_at FROM todos WHERE id = ?1", params![id], |r| r.get(0))
                .unwrap()
        };

        conn.execute("UPDATE todos SET title = '一' WHERE id = ?1", params![id]).unwrap();
        let ts1 = stamp(&conn);
        conn.execute("UPDATE todos SET done = 1 WHERE id = ?1", params![id]).unwrap();
        let ts2 = stamp(&conn);

        assert!(ts1 > 1_600_000_000_000, "戳是 epoch 毫秒量级");
        assert!(ts2 > ts1, "同秒内两次更新也必须严格递增");
        assert!(ts2 - ts1 < 1000, "两次更新间隔不到 1 秒，戳差必须 < 1000（整秒实现做不到）");

        // 墓碑同样是毫秒口径。只锁「写了两枚、epoch 毫秒量级」——不锁 `% 1000 != 0`
        // （julianday 恰好落在整千上的 1/1000 概率会让用例偶发红），毫秒精度的区分力
        // 由上面 ts2 - ts1 < 1000 那条承担。另外墓碑是纯 now、不做 MAX 单调：系统时钟
        // ~15.6ms 才跳一次，同一窗口内删除，墓碑戳会比该行刚被 MAX 推高的编辑戳小 1~2ms；
        // 对服务端 LWW 无影响（比较对象是上次推送的戳，远小于它），这里不作为约束。
        conn.execute("INSERT INTO todos (title) VALUES ('删一')", []).unwrap();
        let d1 = conn.last_insert_rowid();
        conn.execute("INSERT INTO todos (title) VALUES ('删二')", []).unwrap();
        let d2 = conn.last_insert_rowid();
        conn.execute("UPDATE todos SET sync_uid = '01ARZ3NDEKTSV4RRFFQ69G5FAV' WHERE id = ?1", params![d1]).unwrap();
        conn.execute("UPDATE todos SET sync_uid = '01ARZ3NDEKTSV4RRFFQ69G5FAW' WHERE id = ?1", params![d2]).unwrap();
        conn.execute("DELETE FROM todos WHERE id = ?1", params![d1]).unwrap();
        conn.execute("DELETE FROM todos WHERE id = ?1", params![d2]).unwrap();
        let stamps: Vec<i64> = conn
            .prepare("SELECT deleted_at_ms FROM sync_tombstones WHERE entity = 'todo'")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(stamps.len(), 2, "两条已同步的行各留一枚墓碑");
        assert!(stamps.iter().all(|ms| *ms > 1_600_000_000_000), "墓碑戳是 epoch 毫秒: {stamps:?}");
    }

    /// 本地专有列（不在载荷里、对端不认）的 UPDATE 既不标脏也不推戳：
    /// - todo：remind_fired（提醒已响）、remind_notify_mode
    /// - snippet：copy_count、last_copied_at
    /// - web 书签：icon / args / zone_id / sort_order / remark_label / last_launched_at
    /// 否则桌面任何一次本地操作都会把 sync_updated_at 推到「现在」，手机稍早的完成就被 LWW 判旧
    /// 丢掉，桌面还会把旧状态推回云端。同步列（title / quadrant / content / name）照旧推戳标脏。
    #[test]
    fn local_only_columns_do_not_bump_stamp_or_dirty() {
        let conn = init_in_memory().unwrap();
        conn.execute("INSERT INTO todos (title) VALUES ('本地专有')", []).unwrap();
        let tid = conn.last_insert_rowid();
        let s = crate::repo::snippet::create(&conn, "提示词", "内容", &[]).unwrap();
        let sid = s.id;
        conn.execute(
            "INSERT INTO resources (kind, name, target) VALUES ('web', '书签', 'https://example.com')",
            [],
        )
        .unwrap();
        let rid = conn.last_insert_rowid();
        let old = 1_700_000_000_000_i64;
        conn.execute("UPDATE todos SET sync_updated_at = ?1 WHERE id = ?2", params![old, tid]).unwrap();
        conn.execute("UPDATE snippets SET sync_updated_at = ?1 WHERE id = ?2", params![old, sid]).unwrap();
        conn.execute("UPDATE resources SET sync_updated_at = ?1 WHERE id = ?2", params![old, rid]).unwrap();
        conn.execute("DELETE FROM sync_outbox", []).unwrap();
        let stamp = |table: &str, id: i64| -> i64 {
            conn.query_row(&format!("SELECT sync_updated_at FROM {table} WHERE id = ?1"), params![id], |r| r.get(0))
                .unwrap()
        };

        // ---- 本地专有列：走 repo 入口（一.2 修的就是这几处）----
        crate::repo::todo::mark_remind_fired(&conn, tid).unwrap();
        conn.execute("UPDATE todos SET remind_notify_mode = 'silent' WHERE id = ?1", params![tid]).unwrap();
        crate::repo::snippet::record_copy(&conn, sid).unwrap();
        conn.execute(
            "UPDATE resources SET icon = 'i.png', args = '-x', zone_id = NULL, sort_order = 3,
                                    remark_label = '备注', last_launched_at = 1 WHERE id = ?1",
            params![rid],
        )
        .unwrap();
        assert_eq!(outbox_count(&conn), 0, "本地专有列不标脏");
        assert_eq!(stamp("todos", tid), old, "remind_fired / remind_notify_mode 不推戳");
        assert_eq!(stamp("snippets", sid), old, "copy_count / last_copied_at 不推戳");
        assert_eq!(stamp("resources", rid), old, "web 行的本地列不推戳");

        // ---- 同步列：照旧推戳 + 标脏 ----
        conn.execute("UPDATE todos SET quadrant = 1 WHERE id = ?1", params![tid]).unwrap();
        assert_eq!(outbox_count(&conn), 1, "quadrant 在载荷里，改了就标脏");
        let after_quadrant = stamp("todos", tid);
        assert!(after_quadrant > old, "quadrant 推戳");
        conn.execute("UPDATE snippets SET content = '新内容' WHERE id = ?1", params![sid]).unwrap();
        conn.execute("UPDATE resources SET name = '新书签' WHERE id = ?1", params![rid]).unwrap();
        assert_eq!(outbox_count(&conn), 3, "三张表各一条");
        assert!(stamp("snippets", sid) > old && stamp("resources", rid) > old);

        // ---- 标脏之后再碰本地专有列：戳不动、outbox 仍收敛为一条 ----
        let before = stamp("todos", tid);
        conn.execute("UPDATE todos SET title = '本地专有 2' WHERE id = ?1", params![tid]).unwrap();
        assert!(stamp("todos", tid) > before, "本地编辑推戳");
        let edited = stamp("todos", tid);
        crate::repo::todo::mark_remind_fired(&conn, tid).unwrap();
        assert_eq!(stamp("todos", tid), edited, "编辑之后再响提醒不推戳");
        assert_eq!(outbox_count(&conn), 3, "重复更新收敛，不堆事件");
    }

    /// 文件夹改名 / 移动 → 该文件夹及**全部后代文件夹**里的文本笔记都要标脏并推戳
    /// （载荷里的 folder 是逐级拼出来的路径）；树根笔记、表格笔记不动。
    #[test]
    fn note_folder_rename_marks_descendant_notes_dirty() {
        let conn = init_in_memory().unwrap();
        let a = crate::repo::note_folder::create(&conn, "A", None).unwrap();
        let b = crate::repo::note_folder::create(&conn, "B", Some(a.id)).unwrap();
        let c = crate::repo::note_folder::create(&conn, "C", Some(b.id)).unwrap();
        let n1 = crate::repo::note::create_in(&conn, "直接子", "", Some(a.id), "").unwrap();
        let n2 = crate::repo::note::create_in(&conn, "孙子", "", Some(c.id), "").unwrap();
        let n3 = crate::repo::note::create_in(&conn, "树根", "", None, "").unwrap();
        // 同在 A 下的表格笔记：kind='sheet' 不参与笔记同步，不得标脏
        conn.execute(
            "INSERT INTO notes (title, content, folder_id, kind) VALUES ('表格', 'xhub-sheet://x', ?1, 'sheet')",
            params![a.id],
        )
        .unwrap();
        let sheet = conn.last_insert_rowid();
        for (i, nid) in [n1.id, n2.id, n3.id, sheet].into_iter().enumerate() {
            conn.execute("UPDATE notes SET sync_uid = ?1 WHERE id = ?2", params![format!("01ARZ3NDEKTSV4RRFFQ69G5FA{i}"), nid])
                .unwrap();
        }
        let old = 1_700_000_000_000_i64;
        conn.execute("UPDATE notes SET sync_updated_at = ?1", params![old]).unwrap();
        conn.execute("DELETE FROM sync_outbox", []).unwrap();

        // 改 A 的名字：A 下的 n1 与 C（A→B→C）下的 n2 路径都变了；树根 n3、表格 sheet 不变
        crate::repo::note_folder::rename(&conn, a.id, "A2").unwrap();
        let mut dirty: Vec<i64> = conn
            .prepare("SELECT rowid_ref FROM sync_outbox WHERE entity = 'note'")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        dirty.sort_unstable();
        let mut expect = vec![n1.id, n2.id];
        expect.sort_unstable();
        assert_eq!(dirty, expect, "只标 A 及其后代文件夹里的文本笔记");
        assert_eq!(outbox_count(&conn), 2, "无 uid / 非文本的实体不混进别的 outbox 行");
        let stamp = |id: i64| -> i64 {
            conn.query_row("SELECT sync_updated_at FROM notes WHERE id = ?1", params![id], |r| r.get(0)).unwrap()
        };
        assert!(stamp(n1.id) > old && stamp(n2.id) > old, "后代笔记推戳");
        assert_eq!(stamp(n3.id), old, "树根笔记不动");
        assert_eq!(stamp(sheet), old, "表格笔记不动");

        // 移动（parent_id 变化）同样要标：把 B 挪到树根，C 下的 n2 路径又变了一次
        conn.execute("DELETE FROM sync_outbox", []).unwrap();
        conn.execute("UPDATE note_folders SET parent_id = NULL WHERE id = ?1", params![b.id]).unwrap();
        assert_eq!(outbox_count(&conn), 1, "只有 B 子树里的 n2 受影响");
    }

    #[test]
    fn sync_timestamp_conversion_roundtrips() {
        let ms = 1_730_000_123_456i64;
        let text = format_local_ts_ms(ms);
        assert_eq!(parse_local_ts_ms(&text), Some(ms));
        assert_eq!(parse_local_ts_ms("不是时间"), None);
    }

    #[test]
    fn fresh_db_has_unified_resources() {
        let conn = init_in_memory().unwrap();
        conn.execute(
            "INSERT INTO resources (kind, name, target, category) VALUES ('app', 'VS Code', '/x/code.exe', NULL)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO resources (kind, name, target, category) VALUES ('file', '报告', 'C:/docs/report.pdf', '文档')",
            [],
        )
        .unwrap();
        let n: i64 = conn
            .query_row("SELECT COUNT(*) FROM resources", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 2);
        assert!(!table_exists(&conn, "groups"));
        assert!(!table_exists(&conn, "files"));
    }

    #[test]
    fn legacy_group_files_schema_migrates() {
        // 构造旧版库：groups + 带 group_id 的 resources + files
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "
            CREATE TABLE groups (
              id INTEGER PRIMARY KEY AUTOINCREMENT,
              name TEXT NOT NULL,
              sort_order INTEGER NOT NULL DEFAULT 0,
              created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now')),
              updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now'))
            );
            CREATE TABLE resources (
              id INTEGER PRIMARY KEY AUTOINCREMENT,
              group_id INTEGER NOT NULL REFERENCES groups(id) ON DELETE CASCADE,
              kind TEXT NOT NULL CHECK (kind IN ('app', 'web')),
              name TEXT NOT NULL,
              target TEXT NOT NULL,
              icon TEXT,
              args TEXT,
              sort_order INTEGER NOT NULL DEFAULT 0,
              created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now')),
              updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now'))
            );
            CREATE TABLE files (
              id INTEGER PRIMARY KEY AUTOINCREMENT,
              name TEXT NOT NULL,
              path TEXT NOT NULL,
              category TEXT NOT NULL DEFAULT '其他',
              created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now')),
              updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now'))
            );
            INSERT INTO groups (id, name) VALUES (1, '开发');
            INSERT INTO resources (id, group_id, kind, name, target) VALUES (1, 1, 'app', 'VS Code', '/x/code.exe');
            INSERT INTO resources (id, group_id, kind, name, target) VALUES (2, 1, 'web', 'GitHub', 'https://github.com');
            INSERT INTO files (id, name, path, category) VALUES (1, '报告', 'C:/docs/report.pdf', '文档');
            INSERT INTO files (id, name, path, category) VALUES (2, '照片', 'C:/pics/a.png', '图片');
            ",
        )
        .unwrap();

        migrate(&conn).unwrap();

        let n: i64 = conn
            .query_row("SELECT COUNT(*) FROM resources", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 4);
        assert!(!table_exists(&conn, "groups"));
        assert!(!table_exists(&conn, "files"));

        // 文件已并入，kind='file' 且分类保留
        let files: Vec<(String, String, Option<String>)> = conn
            .prepare("SELECT name, kind, category FROM resources WHERE kind = 'file' ORDER BY id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].1, "file");
        assert_eq!(files[0].2.as_deref(), Some("文档"));
        assert_eq!(files[1].2.as_deref(), Some("图片"));

        // 原 app/web 资源保留
        let apps: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM resources WHERE kind IN ('app', 'web')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(apps, 2);
    }

    #[test]
    fn legacy_todos_schema_migrates() {
        // 构造旧版库：todos 表无 due_at/remind_at/remind_fired/parent_id 列（v0.3.3 及更早），
        // 且已有数据。迁移必须先补列、后建引用新列的索引——若 CREATE INDEX 混在
        // migrate() 开头的建表批次里，老库会因「no such column: parent_id」启动崩溃。
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "
            CREATE TABLE todos (
              id INTEGER PRIMARY KEY AUTOINCREMENT,
              title TEXT NOT NULL,
              done INTEGER NOT NULL DEFAULT 0,
              priority INTEGER NOT NULL DEFAULT 0,
              created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now')),
              updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now')),
              completed_at TEXT
            );
            INSERT INTO todos (title, done) VALUES ('迁移前的老待办', 0);
            ",
        )
        .unwrap();

        migrate(&conn).unwrap();

        // 新列已补齐
        let cols: Vec<String> = conn
            .prepare("PRAGMA table_info(todos)")
            .unwrap()
            .query_map([], |row| row.get(1))
            .unwrap()
            .collect::<rusqlite::Result<Vec<String>>>()
            .unwrap();
        for col in ["due_at", "remind_at", "remind_fired", "parent_id", "sort_order"] {
            assert!(cols.iter().any(|c| c == col), "缺列 {col}");
        }

        // 引用新列的索引已创建
        for idx in ["idx_todos_parent", "idx_todos_remind"] {
            let n: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type='index' AND name=?1",
                    params![idx],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(n, 1, "缺索引 {idx}");
        }

        // 老数据完好，且新列取默认值
        let (title, due, parent): (String, Option<i64>, Option<i64>) = conn
            .query_row(
                "SELECT title, due_at, parent_id FROM todos WHERE id = 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(title, "迁移前的老待办");
        assert_eq!(due, None);
        assert_eq!(parent, None);
    }

    /// issue #64：旧库 resources 无 allow_multi 列 → migrate 幂等补列、默认 0（单开），repo 读取正常。
    #[test]
    fn legacy_resources_schema_gets_allow_multi_default_zero() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "
            CREATE TABLE resources (
              id INTEGER PRIMARY KEY AUTOINCREMENT,
              kind TEXT NOT NULL CHECK (kind IN ('app', 'web', 'file')),
              name TEXT NOT NULL,
              target TEXT NOT NULL,
              category TEXT,
              icon TEXT,
              args TEXT,
              is_command INTEGER NOT NULL DEFAULT 0,
              description TEXT,
              remark TEXT,
              remark_label TEXT,
              sort_order INTEGER NOT NULL DEFAULT 0,
              last_launched_at TEXT,
              created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now')),
              updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now'))
            );
            INSERT INTO resources (kind, name, target) VALUES ('app', '旧应用', 'C:/old.exe');
            ",
        )
        .unwrap();
        migrate(&conn).unwrap();
        migrate(&conn).unwrap();
        let cols: Vec<String> = conn
            .prepare("PRAGMA table_info(resources)")
            .unwrap()
            .query_map([], |row| row.get(1))
            .unwrap()
            .collect::<rusqlite::Result<Vec<String>>>()
            .unwrap();
        assert!(cols.iter().any(|c| c == "allow_multi"), "resources 缺 allow_multi");
        let r = crate::repo::resource::list_all(&conn).unwrap();
        assert_eq!(r.len(), 1);
        assert!(
            !r[0].allow_multi,
            "旧资源应默认不允许（保持单开/已运行则调度前台）"
        );
    }

    #[test]
    fn legacy_v033_full_schema_migrates_twice_and_works() {
        // v0.3.3 → v0.4.1 直接升级路径：0.3.3 与 0.4.1 的建表差异只有两处——
        // todos 缺 due_at/remind_at/remind_fired/parent_id，countdowns 缺 auto_paused；
        // 其余表结构相同（由 IF NOT EXISTS 兜底）。本测试构造这两张差异表 + 存量数据，
        // 验证：migrate 连跑两次都成功（幂等）、老数据无损、业务层 repo 正常读写、级联删除生效。
        let conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        conn.execute_batch(
            "
            CREATE TABLE todos (
              id INTEGER PRIMARY KEY AUTOINCREMENT,
              title TEXT NOT NULL,
              done INTEGER NOT NULL DEFAULT 0,
              priority INTEGER NOT NULL DEFAULT 0,
              created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now')),
              updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now')),
              completed_at TEXT
            );
            CREATE TABLE countdowns (
              id INTEGER PRIMARY KEY AUTOINCREMENT,
              name TEXT NOT NULL,
              repeat_mode TEXT NOT NULL DEFAULT 'once' CHECK (repeat_mode IN ('once', 'daily', 'interval')),
              end_at INTEGER NOT NULL,
              total_ms INTEGER NOT NULL DEFAULT 0,
              interval_minutes INTEGER,
              paused INTEGER NOT NULL DEFAULT 0,
              paused_remaining_ms INTEGER,
              finished INTEGER NOT NULL DEFAULT 0,
              floated INTEGER NOT NULL DEFAULT 0,
              float_x REAL,
              float_y REAL,
              created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now')),
              updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now'))
            );
            INSERT INTO todos (title, done) VALUES ('升级前待办A', 0);
            INSERT INTO todos (title, done, completed_at) VALUES ('升级前待办B', 1, '2026-08-01 10:00:00.000');
            INSERT INTO countdowns (name, end_at, total_ms) VALUES ('升级前倒计时', 9999999999999, 60000);
            ",
        )
        .unwrap();

        // 连跑两次：第二次验证已迁移库上的幂等性（不重复加列/建索引报错）
        migrate(&conn).unwrap();
        migrate(&conn).unwrap();

        // 差异列全部补齐
        let cols: Vec<String> = conn
            .prepare("PRAGMA table_info(todos)")
            .unwrap()
            .query_map([], |row| row.get(1))
            .unwrap()
            .collect::<rusqlite::Result<Vec<String>>>()
            .unwrap();
        for col in ["due_at", "remind_at", "remind_fired", "parent_id", "sort_order"] {
            assert!(cols.iter().any(|c| c == col), "todos 缺列 {col}");
        }
        let cd_cols: Vec<String> = conn
            .prepare("PRAGMA table_info(countdowns)")
            .unwrap()
            .query_map([], |row| row.get(1))
            .unwrap()
            .collect::<rusqlite::Result<Vec<String>>>()
            .unwrap();
        assert!(cd_cols.iter().any(|c| c == "auto_paused"), "countdowns 缺 auto_paused");

        // 存量数据无损
        let todo_n: i64 = conn
            .query_row("SELECT COUNT(*) FROM todos", [], |r| r.get(0))
            .unwrap();
        assert_eq!(todo_n, 2);
        let cd_n: i64 = conn
            .query_row("SELECT COUNT(*) FROM countdowns", [], |r| r.get(0))
            .unwrap();
        assert_eq!(cd_n, 1);

        // 业务层读取正常（SELECT 引用全部新列，迁移不完整会在此暴露）
        let todos = crate::repo::todo::list(&conn).unwrap();
        assert_eq!(todos.len(), 2);
        assert!(todos.iter().all(|t| t.due_at.is_none() && t.parent_id.is_none()));

        // 新能力可用：父子级联删除（外键 ON DELETE CASCADE 经 ALTER 补列后生效）
        let parent = crate::repo::todo::create(&conn, "父待办", None, None).unwrap();
        let child = crate::repo::todo::create(&conn, "子待办", Some(parent.id), None).unwrap();
        let removed = crate::repo::todo::delete(&conn, parent.id).unwrap();
        assert_eq!(removed, vec![child.id]);
        let left: i64 = conn
            .query_row("SELECT COUNT(*) FROM todos WHERE id IN (?1, ?2)", params![parent.id, child.id], |r| r.get(0))
            .unwrap();
        assert_eq!(left, 0);
    }

    #[test]
    fn legacy_notes_schema_migrates_and_seeds_builtin() {
        // 速记改造迁移：老库（notes/tags 无新列、无 note_folders/note_links）补列 + 内置种子 +
        // 索引，连跑两次幂等；业务层 SELECT 引用新列能通过（迁移不完整会在此暴露）。
        let conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        conn.execute_batch(
            "
            CREATE TABLE notes (
              id INTEGER PRIMARY KEY AUTOINCREMENT,
              title TEXT NOT NULL DEFAULT '',
              content TEXT NOT NULL DEFAULT '',
              created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now')),
              updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now'))
            );
            CREATE TABLE tags (
              id INTEGER PRIMARY KEY AUTOINCREMENT,
              name TEXT NOT NULL UNIQUE,
              created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now'))
            );
            CREATE TABLE note_tags (
              note_id INTEGER NOT NULL REFERENCES notes(id) ON DELETE CASCADE,
              tag_id INTEGER NOT NULL REFERENCES tags(id) ON DELETE CASCADE,
              PRIMARY KEY (note_id, tag_id)
            );
            INSERT INTO notes (title, content) VALUES ('老笔记', '正文');
            INSERT INTO tags (name) VALUES ('工作');
            ",
        )
        .unwrap();

        migrate(&conn).unwrap();
        migrate(&conn).unwrap();

        let cols: Vec<String> = conn
            .prepare("PRAGMA table_info(notes)")
            .unwrap()
            .query_map([], |row| row.get(1))
            .unwrap()
            .collect::<rusqlite::Result<Vec<String>>>()
            .unwrap();
        for col in ["folder_id", "source_url", "deleted_at"] {
            assert!(cols.iter().any(|c| c == col), "notes 缺列 {col}");
        }
        assert!(table_exists(&conn, "note_folders"));
        assert!(table_exists(&conn, "note_links"));

        // 内置种子只一份（剪藏 + AI 记忆两个内置文件夹，各一条）
        let n: i64 = conn
            .query_row("SELECT COUNT(*) FROM note_folders WHERE builtin = 1", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 2, "内置文件夹应各有一条：剪藏 + AI 记忆");
        let names: Vec<String> = conn
            .prepare("SELECT name FROM note_folders WHERE builtin = 1 ORDER BY name")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert!(names.iter().any(|x| x == "剪藏") && names.iter().any(|x| x == "AI 记忆"), "{names:?}");
        let n: i64 = conn
            .query_row("SELECT COUNT(*) FROM tags WHERE builtin = 1", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 1, "内置标签应只有一条");

        // 老数据无损 + 新列默认值
        let notes = crate::repo::note::list(&conn).unwrap();
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].folder_id, None);
        assert_eq!(notes[0].source_url, "");
        assert_eq!(notes[0].deleted_at, None);

        // 新能力可用：建文件夹 + 移笔记进去（外键生效）
        let f = crate::repo::note_folder::create(&conn, "项目", None).unwrap();
        crate::repo::note::set_folder(&conn, notes[0].id, Some(f.id)).unwrap();
        let got = crate::repo::note::get(&conn, notes[0].id).unwrap();
        assert_eq!(got.folder_id, Some(f.id));
    }

    #[test]
    fn legacy_chat_sessions_gain_compaction_columns() {
        // 长会话压缩（2026-12-30）：老库 chat_sessions 没有摘要/边界两列，迁移幂等补齐，
        // 默认值 = 未压缩（空摘要 / 边界 0），存量会话升级后行为不变
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE chat_sessions (
               id INTEGER PRIMARY KEY AUTOINCREMENT,
               title TEXT NOT NULL DEFAULT '新对话',
               model_name TEXT NOT NULL DEFAULT '',
               created_at TEXT NOT NULL DEFAULT '',
               updated_at TEXT NOT NULL DEFAULT ''
             );
             INSERT INTO chat_sessions (id) VALUES (1);",
        )
        .unwrap();
        migrate(&conn).unwrap();
        migrate(&conn).unwrap();
        let cols: Vec<String> = conn
            .prepare("PRAGMA table_info(chat_sessions)")
            .unwrap()
            .query_map([], |row| row.get(1))
            .unwrap()
            .collect::<rusqlite::Result<Vec<String>>>()
            .unwrap();
        for col in ["compacted_summary", "compacted_before_msg_id"] {
            assert!(cols.iter().any(|c| c == col), "chat_sessions 缺列 {col}");
        }
        for col in ["memory_note_id"] {
            assert!(cols.iter().any(|c| c == col), "chat_sessions 缺列 {col}（记忆笔记，2027-01-01）");
        }
        let (summary, before): (String, i64) = conn
            .query_row(
                "SELECT compacted_summary, compacted_before_msg_id FROM chat_sessions WHERE id = 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((summary.as_str(), before), ("", 0));
        // 「AI 记忆」内置文件夹（会话 / 工作区记忆笔记的归宿）：种子幂等，builtin 受保护
        for _ in 0..2 {
            let fid = crate::repo::note_folder::builtin_id_by_name(&conn, crate::repo::note::MEMORY_FOLDER)
                .unwrap()
                .expect("迁移后应有「AI 记忆」内置文件夹");
            let f = crate::repo::note_folder::get(&conn, fid).unwrap();
            assert!(f.builtin && f.name == "AI 记忆");
        }
        let ws_cols: Vec<String> = conn
            .prepare("PRAGMA table_info(workspaces)").unwrap()
            .query_map([], |row| row.get(1)).unwrap()
            .collect::<rusqlite::Result<Vec<String>>>().unwrap();
        assert!(ws_cols.iter().any(|c| c == "memory_note_id"), "workspaces 缺列 memory_note_id");
    }

    #[test]
    fn legacy_workspace_paths_strip_verbatim_prefix() {
        // 工作区路径归一（2026-12-31）：存量 `\\?\E:\…` 落库形态剥成普通路径；普通路径不动；连跑幂等
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE workspaces (
               id INTEGER PRIMARY KEY AUTOINCREMENT,
               name TEXT NOT NULL DEFAULT '',
               path TEXT NOT NULL UNIQUE,
               is_default INTEGER NOT NULL DEFAULT 0,
               created_at TEXT NOT NULL DEFAULT '',
               updated_at TEXT NOT NULL DEFAULT ''
             );
             INSERT INTO workspaces (id, name, path) VALUES
               (1, '测试', '\\\\?\\E:\\workspace\\test'),
               (2, '普通', 'E:\\workspace\\plain');",
        )
        .unwrap();
        migrate(&conn).unwrap();
        let rows: Vec<(i64, String)> = conn
            .prepare("SELECT id, path FROM workspaces ORDER BY id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert!(rows.iter().any(|(id, p)| *id == 1 && p == "E:\\workspace\\test"), "{rows:?}");
        assert!(rows.iter().any(|(id, p)| *id == 2 && p == "E:\\workspace\\plain"), "{rows:?}");
        assert!(!rows.iter().any(|(_, p)| p.starts_with(r"\\?\")), "{rows:?}");
        migrate(&conn).unwrap();
        let n: i64 = conn.query_row("SELECT COUNT(*) FROM workspaces WHERE path LIKE '\\\\?\\%'", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 0);
    }

    #[test]
    fn legacy_chat_messages_gain_meta_column() {
        // 回合产物卡片：老库 chat_messages 没有 meta 列，迁移幂等补齐；存量行 NULL = 无改动记录
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE chat_sessions (
               id INTEGER PRIMARY KEY AUTOINCREMENT,
               title TEXT NOT NULL DEFAULT '新对话',
               model_name TEXT NOT NULL DEFAULT '',
               created_at TEXT NOT NULL DEFAULT '',
               updated_at TEXT NOT NULL DEFAULT ''
             );
             CREATE TABLE chat_messages (
               id INTEGER PRIMARY KEY AUTOINCREMENT,
               session_id INTEGER NOT NULL REFERENCES chat_sessions(id) ON DELETE CASCADE,
               turn_id TEXT,
               role TEXT NOT NULL CHECK (role IN ('user','assistant','tool')),
               content TEXT NOT NULL DEFAULT '',
               tool_calls TEXT, tool_call_id TEXT, tool_name TEXT, tool_status TEXT,
               hidden INTEGER NOT NULL DEFAULT 0,
               attachments TEXT NOT NULL DEFAULT '',
               created_at TEXT NOT NULL DEFAULT ''
             );
             INSERT INTO chat_sessions (id) VALUES (1);
             INSERT INTO chat_messages (id, session_id, role, content) VALUES (1, 1, 'user', '你好');",
        )
        .unwrap();
        migrate(&conn).unwrap();
        migrate(&conn).unwrap();
        let cols: Vec<String> = conn
            .prepare("PRAGMA table_info(chat_messages)")
            .unwrap()
            .query_map([], |row| row.get(1))
            .unwrap()
            .collect::<rusqlite::Result<Vec<String>>>()
            .unwrap();
        assert!(cols.iter().any(|c| c == "meta"), "chat_messages 缺列 meta");
        let meta: Option<String> = conn
            .query_row("SELECT meta FROM chat_messages WHERE id = 1", [], |r| r.get(0))
            .unwrap();
        assert_eq!(meta, None, "存量行应为 NULL");
        // 补列后带 meta 的插入可用（repo 层 add_message_full 走这组列）
        conn.execute(
            "INSERT INTO chat_messages (session_id, turn_id, role, content, meta) VALUES (1, 't', 'tool', 'x', ?1)",
            params![r#"{"path":"a"}"#],
        )
        .unwrap();
    }

    #[test]
    fn legacy_chat_messages_rebuilds_and_backfills_turns() {
        // Agent 底座（#t42）：老库 chat_messages（CHECK 只放行 user/assistant、无 turn_id/tool_*）
        // 重建为新结构，老数据搬迁 + turn 回填（user 开 turn、assistant 跟随），连跑两次幂等；
        // 新 CHECK 放行 role='tool'，turn 索引建立。
        let conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        conn.execute_batch(
            "
            CREATE TABLE chat_sessions (
              id INTEGER PRIMARY KEY AUTOINCREMENT,
              title TEXT NOT NULL DEFAULT '新对话',
              model_name TEXT NOT NULL DEFAULT '',
              created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now')),
              updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now'))
            );
            CREATE TABLE chat_messages (
              id INTEGER PRIMARY KEY AUTOINCREMENT,
              session_id INTEGER NOT NULL REFERENCES chat_sessions(id) ON DELETE CASCADE,
              role TEXT NOT NULL CHECK (role IN ('user', 'assistant')),
              content TEXT NOT NULL DEFAULT '',
              created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now'))
            );
            CREATE INDEX idx_chat_messages_session ON chat_messages(session_id, id);
            INSERT INTO chat_sessions (id, title) VALUES (1, '旧会话');
            INSERT INTO chat_messages (id, session_id, role, content) VALUES
              (1, 1, 'user', '你好'),
              (2, 1, 'assistant', '你好！'),
              (3, 1, 'user', '再问'),
              (4, 1, 'assistant', '再答');
            ",
        )
        .unwrap();

        migrate(&conn).unwrap();
        migrate(&conn).unwrap(); // 幂等

        // 新列齐备
        let cols: Vec<String> = conn
            .prepare("PRAGMA table_info(chat_messages)")
            .unwrap()
            .query_map([], |row| row.get(1))
            .unwrap()
            .collect::<rusqlite::Result<Vec<String>>>()
            .unwrap();
        for col in ["turn_id", "tool_calls", "tool_call_id", "tool_name", "tool_status"] {
            assert!(cols.iter().any(|c| c == col), "chat_messages 缺列 {col}");
        }
        for col in ["hidden", "attachments", "meta", "reasoning"] {
            assert!(cols.iter().any(|c| c == col), "chat_messages 缺列 {col}（后续增量列）");
        }

        // 老数据无损 + turn 回填成组
        let rows: Vec<(i64, String, Option<String>)> = conn
            .prepare("SELECT id, role, turn_id FROM chat_messages ORDER BY id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[0].2.as_deref(), Some("legacy_1"));
        assert_eq!(rows[1].2, rows[0].2, "assistant 应跟随前一条 user 的 turn");
        assert_eq!(rows[2].2.as_deref(), Some("legacy_3"));
        assert_eq!(rows[3].2, rows[2].2);

        // 新 CHECK 放行 role='tool'（老 CHECK 会拒绝）
        conn.execute(
            "INSERT INTO chat_messages (session_id, turn_id, role, content, tool_call_id, tool_name, tool_status)
             VALUES (1, 'turn_x', 'tool', '[]', 'call_1', 'list_todos', 'ok')",
            [],
        )
        .unwrap();

        // turn 索引存在（重建会连带删掉旧索引，迁移后必须补回）
        for idx in ["idx_chat_messages_session", "idx_chat_messages_turn"] {
            let n: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type='index' AND name=?1",
                    params![idx],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(n, 1, "缺索引 {idx}");
        }
    }

    #[test]
    fn ai_usage_table_is_dropped_on_migrate() {
        // 构造旧版库：含 ai_usage 表（旧版 token 统计专用）及其索引，模拟老用户升级
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "
            CREATE TABLE ai_usage (
              id INTEGER PRIMARY KEY AUTOINCREMENT,
              session_id TEXT NOT NULL DEFAULT '',
              provider TEXT,
              model TEXT,
              tokens_input INTEGER NOT NULL DEFAULT 0,
              tokens_cache_read INTEGER NOT NULL DEFAULT 0,
              tokens_cache_write INTEGER NOT NULL DEFAULT 0,
              tokens_output INTEGER NOT NULL DEFAULT 0,
              tokens_reasoning INTEGER NOT NULL DEFAULT 0,
              cost REAL NOT NULL DEFAULT 0,
              time_created INTEGER NOT NULL,
              source TEXT NOT NULL DEFAULT 'remote'
            );
            CREATE INDEX idx_ai_usage_time ON ai_usage(time_created);
            INSERT INTO ai_usage (session_id, tokens_input, tokens_output, time_created)
              VALUES ('s1', 100, 200, 1);
            ",
        )
        .unwrap();

        migrate(&conn).unwrap();

        // ai_usage 表与索引被清除，核心表正常建立（其它数据不受影响）
        assert!(!table_exists(&conn, "ai_usage"));
        assert!(table_exists(&conn, "resources"));
        assert!(table_exists(&conn, "notes"));
        let idx: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='index' AND name='idx_ai_usage_time'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(idx, 0);
    }

    /// 守卫：四张同步表的 `AFTER UPDATE OF <同步列>` 清单必须覆盖全部「载荷里有的列」——
    /// 每列要么在清单里，要么是明确的本机专有列（id / sync 列 / 只在本机生效的列）。
    /// 以后给业务表加列却忘了同步（或忘了加进列清单），这里会红。
    #[test]
    fn sync_trigger_column_lists_cover_all_synced_columns() {
        let conn = init_in_memory().unwrap();
        let cols_of = |table: &str| -> Vec<String> {
            conn.prepare(&format!("PRAGMA table_info({table})"))
                .unwrap()
                .query_map([], |r| r.get(1))
                .unwrap()
                .collect::<rusqlite::Result<Vec<String>>>()
                .unwrap()
        };
        let trigger_sql = |name: &str| -> String {
            conn.query_row(
                "SELECT sql FROM sqlite_master WHERE type='trigger' AND name=?1",
                params![name],
                |r| r.get(0),
            )
            .unwrap_or_else(|e| panic!("缺触发器 {name}: {e}"))
        };
        let trigger_cols = |name: &str| -> Vec<String> {
            let sql = trigger_sql(name);
            let after = sql
                .split("AFTER UPDATE OF ")
                .nth(1)
                .unwrap_or_else(|| panic!("{name} 不是 UPDATE OF 触发器: {sql}"));
            after
                .split(" ON ")
                .next()
                .unwrap()
                .split(',')
                .map(|s| s.trim().to_string())
                .collect()
        };

        // 本机专有列（不在同步载荷里）：id / 内部同步列 / 只影响本机的展示与统计列。
        // notes.kind、resources.kind 不直接进 UPDATE 清单，由 *_sync_retire 触发器单独处理。
        let cases: [(&str, &str, &[&str]); 4] = [
            (
                "todos",
                "trg_todo_sync_upd",
                &["id", "remind_fired", "remind_notify_mode", "version", "sync_uid", "sync_updated_at"],
            ),
            ("notes", "trg_note_sync_upd", &["id", "kind", "sync_uid", "sync_updated_at"]),
            (
                "snippets",
                "trg_prompt_sync_upd",
                &["id", "copy_count", "last_copied_at", "sync_uid", "sync_updated_at"],
            ),
            (
                "resources",
                "trg_bookmark_sync_upd",
                &[
                    "id", "kind", "icon", "args", "is_command", "allow_multi", "remark", "remark_label",
                    "sort_order", "last_launched_at", "zone_id", "sync_uid", "sync_updated_at",
                ],
            ),
        ];
        for (table, trig, local_only) in cases {
            let cols = cols_of(table);
            let listed = trigger_cols(trig);
            for col in &cols {
                let in_list = listed.iter().any(|c| c == col);
                let known_local = local_only.contains(&col.as_str());
                assert!(
                    in_list || known_local,
                    "{table}.{col} 既不在 {trig} 的同步列清单里，也不在已知本机专有列清单里——同步字段加列漏了"
                );
            }
            for col in &listed {
                assert!(cols.iter().any(|c| c == col), "{trig} 列清单里的 {col} 不在 {table} 表里");
            }
            // 标脏触发器（upd）与推戳触发器（ts）的列清单必须一致，否则会出现「标脏但不推戳」或反之
            let ts = trig.replace("_upd", "_ts");
            assert_eq!(listed, trigger_cols(&ts), "{trig} 与 {ts} 的列清单不一致");
        }
    }

    /// 删除触发器顺手清掉该 uid 的行级 schema_rev（否则每删一行就永久留一条侧表记录）。
    #[test]
    fn sync_delete_clears_row_schema_rev() {
        let conn = init_in_memory().unwrap();
        conn.execute("INSERT INTO todos (title) VALUES ('要删')", []).unwrap();
        let id = conn.last_insert_rowid();
        let uid = "01ARZ3NDEKTSV4RRFFQ69G5FAV";
        conn.execute("UPDATE todos SET sync_uid = ?1 WHERE id = ?2", params![uid, id]).unwrap();
        conn.execute(
            "INSERT INTO sync_schema_rev (entity, uid, rev) VALUES ('todo', ?1, 2)",
            params![uid],
        )
        .unwrap();
        conn.execute("DELETE FROM todos WHERE id = ?1", params![id]).unwrap();
        let n: i64 = conn
            .query_row("SELECT COUNT(*) FROM sync_schema_rev WHERE entity='todo' AND uid=?1", params![uid], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0, "本地删除后行级 rev 不留在侧表里");
    }

    /// 「AI 记忆」文件夹不参与云同步（2027-01-01）：升级时把可能已上云的记忆笔记写 delete outbox +
    /// 墓碑（清云端副本，本地保留），一次性（sync_meta 标记）且幂等；未配对同步的库跳过清理。
    #[test]
    fn memory_notes_are_retired_from_sync_on_upgrade() {
        use crate::repo::note::{self, MEMORY_FOLDER};
        let conn = init_in_memory().unwrap();
        // 模拟升级前：清掉一次性标记、模拟已配对同步
        conn.execute("DELETE FROM sync_meta WHERE k = 'note_memory_excluded_v1'", []).unwrap();
        conn.execute("INSERT OR REPLACE INTO sync_meta(k, v) VALUES ('space_id', 'sp_test')", []).unwrap();
        let mem = crate::repo::note_folder::builtin_id_by_name(&conn, MEMORY_FOLDER).unwrap().unwrap();
        let n = note::create_in(&conn, "记忆", "内容", Some(mem), "").unwrap();
        let uid = "01MEMORYMIGRATE000000000001";
        conn.execute("UPDATE notes SET sync_uid = ?1 WHERE id = ?2", params![uid, n.id]).unwrap();
        conn.execute("INSERT INTO sync_schema_rev(entity, uid, rev) VALUES ('note', ?1, 2)", params![uid]).unwrap();
        conn.execute("DELETE FROM sync_outbox", []).unwrap();
        conn.execute("DELETE FROM sync_tombstones", []).unwrap();

        migrate(&conn).unwrap();
        let (op, out_uid): (String, Option<String>) = conn
            .query_row(
                "SELECT op, uid FROM sync_outbox WHERE entity = 'note' AND rowid_ref = ?1",
                params![n.id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(op, "delete", "升级后记忆笔记应发 delete 清云端");
        assert_eq!(out_uid.as_deref(), Some(uid));
        assert!(crate::sync::repo::tombstone_get(&conn, "note", uid).unwrap().is_some(), "应留墓碑");
        let rev_rows: i64 = conn
            .query_row("SELECT COUNT(*) FROM sync_schema_rev WHERE entity='note' AND uid=?1", params![uid], |r| r.get(0))
            .unwrap();
        assert_eq!(rev_rows, 0, "清理后行级 rev 应删除");
        assert!(note::get(&conn, n.id).is_ok(), "本地记忆笔记保留");

        // 幂等：再次迁移不重复写（删掉 outbox 后确认不会重新生成）
        conn.execute("DELETE FROM sync_outbox", []).unwrap();
        migrate(&conn).unwrap();
        let cnt: i64 = conn
            .query_row("SELECT COUNT(*) FROM sync_outbox WHERE entity='note' AND rowid_ref=?1", params![n.id], |r| r.get(0))
            .unwrap();
        assert_eq!(cnt, 0, "清理只做一次（sync_meta 标记）");
    }
}
