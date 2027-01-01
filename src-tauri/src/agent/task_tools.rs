//! 任务清单工具（ADR 0018 §6）：`task_create` / `task_update` / `task_list`，内存态、回合内有效、不落库。
//! 多步任务让模型自己列清单标完成——时间线顶部的进度块用户能看到走到哪一步，压缩摘要也要求保留未完成项。
//! `create` / `update` 是 WorkspaceWrite（Ask 档免确认、只读档不用）；`list` 是 Read。

use serde_json::{json, Value};

use super::approval::Level;
use super::tools::{AgentTool, ToolCtx, ToolOutcome};
use crate::chat::TaskItem;

fn tasks_of(ctx: &ToolCtx) -> Option<std::sync::Arc<std::sync::Mutex<Vec<TaskItem>>>> {
    ctx.tasks.cloned()
}

fn arg_str<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key).and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty())
}

fn render(list: &[TaskItem]) -> String {
    if list.is_empty() {
        return "（任务清单为空）".into();
    }
    list.iter()
        .map(|t| {
            let mark = match t.status.as_str() {
                "done" => "✔",
                "in_progress" => "▶",
                _ => "○",
            };
            let indent = if t.parent_id.is_some() { "  " } else { "" };
            format!("{indent}{mark} [{}] {}", t.id, t.title)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

struct TaskCreate;
impl AgentTool for TaskCreate {
    fn name(&self) -> &'static str { "task_create" }
    fn description(&self) -> &'static str {
        "把一个步骤加进任务清单（多步任务先列清单再做，每完成一步用 task_update 标记）。用户能在时间线顶部看到进度。parent_id 可把它挂为子步骤。"
    }
    fn level(&self) -> Level { Level::WorkspaceWrite }
    fn parameters(&self) -> Value {
        json!({"type":"object","properties":{
            "title":{"type":"string","description":"步骤名（一句话，动词开头）"},
            "parent_id":{"type":"integer","description":"可选：父步骤的 id"}
        },"required":["title"]})
    }
    fn execute(&self, args: &Value, ctx: ToolCtx) -> ToolOutcome {
        let Some(tasks) = tasks_of(&ctx) else { return ToolOutcome::err("任务清单不可用", String::new()) };
        let Some(title) = arg_str(args, "title") else { return ToolOutcome::err("缺少 title 参数", String::new()) };
        let parent = args.get("parent_id").and_then(|v| v.as_u64()).map(|n| n as usize);
        let mut list = match tasks.lock() {
            Ok(l) => l,
            Err(_) => return ToolOutcome::err("任务清单不可用", "任务清单锁中毒"),
        };
        if let Some(p) = parent {
            if !list.iter().any(|t| t.id == p) {
                return ToolOutcome::err("父步骤不存在", format!("没有 id 为 {p} 的任务"));
            }
        }
        let id = list.iter().map(|t| t.id).max().unwrap_or(0) + 1;
        list.push(TaskItem { id, title: title.to_string(), status: "pending".into(), parent_id: parent });
        ToolOutcome::ok(format!("已创建任务：{title}"), format!("[{id}] {title}"))
    }
}

struct TaskUpdate;
impl AgentTool for TaskUpdate {
    fn name(&self) -> &'static str { "task_update" }
    fn description(&self) -> &'static str {
        "更新任务状态：pending（未开始）/ in_progress（进行中）/ done（已完成）。开始做一步前标 in_progress，做完立刻标 done。"
    }
    fn level(&self) -> Level { Level::WorkspaceWrite }
    fn parameters(&self) -> Value {
        json!({"type":"object","properties":{
            "id":{"type":"integer","description":"任务 id（task_create 返回或 task_list 列出的 [数字]）"},
            "status":{"type":"string","enum":["pending","in_progress","done"],"description":"新状态"}
        },"required":["id","status"]})
    }
    fn execute(&self, args: &Value, ctx: ToolCtx) -> ToolOutcome {
        let Some(tasks) = tasks_of(&ctx) else { return ToolOutcome::err("任务清单不可用", String::new()) };
        let Some(id) = args.get("id").and_then(|v| v.as_u64()).map(|n| n as usize) else { return ToolOutcome::err("缺少 id 参数", String::new()) };
        let Some(status) = arg_str(args, "status") else { return ToolOutcome::err("缺少 status 参数", String::new()) };
        if !["pending", "in_progress", "done"].contains(&status) {
            return ToolOutcome::err("status 非法", format!("status 只能是 pending / in_progress / done，收到：{status}"));
        }
        let mut list = match tasks.lock() { Ok(l) => l, Err(_) => return ToolOutcome::err("任务清单不可用", String::new()) };
        let Some(t) = list.iter_mut().find(|t| t.id == id) else {
            return ToolOutcome::err("任务不存在", format!("没有 id 为 {id} 的任务，用 task_list 查看现有清单"));
        };
        t.status = status.to_string();
        let title = t.title.clone();
        ToolOutcome::ok(format!("任务 {id} → {status}"), format!("[{id}] {title}"))
    }
}

struct TaskList;
impl AgentTool for TaskList {
    fn name(&self) -> &'static str { "task_list" }
    fn description(&self) -> &'static str { "查看当前任务清单（带状态：○ 未开始 / ▶ 进行中 / ✔ 已完成）。忘记 id 或要确认进度时用。" }
    fn level(&self) -> Level { Level::Read }
    fn parameters(&self) -> Value { json!({"type":"object","properties":{}}) }
    fn execute(&self, _args: &Value, ctx: ToolCtx) -> ToolOutcome {
        let Some(tasks) = tasks_of(&ctx) else { return ToolOutcome::err("任务清单不可用", String::new()) };
        let list = match tasks.lock() { Ok(l) => l, Err(_) => return ToolOutcome::err("任务清单不可用", String::new()) };
        let n = list.len();
        ToolOutcome::ok(format!("清单共 {n} 项"), render(&list))
    }
}

/// 注册（追加在 bash 之后：注册顺序即下发顺序，ADR 0018 缓存优化）
pub fn register_all(reg: &mut super::tools::ToolRegistry) {
    reg.register(Box::new(TaskCreate));
    reg.register(Box::new(TaskUpdate));
    reg.register(Box::new(TaskList));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::tools::ToolRegistry;
    use std::sync::{Arc, Mutex};

    #[test]
    fn task_lifecycle_in_memory() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        let tasks = Arc::new(Mutex::new(Vec::new()));
        let mut reg = ToolRegistry::empty();
        register_all(&mut reg);
        let ctx = || ToolCtx::new(&conn).with_tasks(&tasks);
        let c = reg.get("task_create").unwrap().execute(&json!({"title":"读文件"}), ctx());
        assert!(c.ok, "{}", c.detail);
        let c2 = reg.get("task_create").unwrap().execute(&json!({"title":"改一处","parent_id":1}), ctx());
        assert!(c2.ok);
        let bad = reg.get("task_create").unwrap().execute(&json!({"title":"x","parent_id":9}), ctx());
        assert!(!bad.ok && bad.detail.contains("没有 id 为 9"));
        let u = reg.get("task_update").unwrap().execute(&json!({"id":1,"status":"in_progress"}), ctx());
        assert!(u.ok);
        let bad_status = reg.get("task_update").unwrap().execute(&json!({"id":1,"status":"finished"}), ctx());
        assert!(!bad_status.ok && bad_status.summary.contains("非法"));
        let l = reg.get("task_list").unwrap().execute(&json!({}), ctx());
        assert!(l.ok);
        assert!(l.detail.contains("▶ [1] 读文件") && l.detail.contains("  ○ [2] 改一处"), "{}", l.detail);
        // 无清单上下文：报错不 panic
        let none = reg.get("task_list").unwrap().execute(&json!({}), ToolCtx::new(&conn));
        assert!(!none.ok);
        // create / update 是 WorkspaceWrite（Ask 档免确认），list 是 Read
        assert_eq!(reg.get("task_create").unwrap().level(), Level::WorkspaceWrite);
        assert_eq!(reg.get("task_list").unwrap().level(), Level::Read);
    }
}
