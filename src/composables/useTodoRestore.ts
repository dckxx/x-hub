import type { RepeatRuleInput, Todo, TodoAttachment, TodoAttachmentInput } from '../api/tauri'
import { tauriApi } from '../api/tauri'
import { useStore } from '../stores/workbench'

type Store = ReturnType<typeof useStore>

/**
 * 删除后的「撤销」恢复：把删除瞬间的快照整条写回。
 *
 * 删除走的是级联删除（父条目 + 子待办），恢复只能靠重建，因此这里按快照逐字段回填。
 * 早期版本只回填了标题/优先级/排期/完成态，描述、置顶、标签、周期规则会**静默丢失**
 * ——用户看到「已恢复待办」却拿到一条残缺的待办，属于数据丢失，故统一在这里补齐。
 *
 * 待办卡与待办视图共用这一份（两处各写一遍必然改一处漏一处）。
 *
 * 无法回填的字段：`repeat_done_count` / `repeat_last_done_at`（累计完成次数与上次完成时刻，
 * 没有对外写入命令）——恢复后从 0 重新累计，与 ADR 0009「不逐次留历史」的口径一致。
 *
 * 附件（Q18 定案）：图片文件删除时被移入 `.trash/<旧待办id>`，恢复时按「重建出的新 id」
 * 移回桶目录并重建附件行（restore_todo_attachments 一条命令做完）；引用型文件本来就不
 * 复制，只重建行。快照必须在**删前**抓（`todoAttachmentSnapshot`），删除后查不回来。
 */
export function useTodoRestore() {
  const store = useStore()
  return async function restoreTodo(
    parent: Todo,
    kids: readonly Todo[],
    parentTagIds: readonly number[],
    attachments: Record<number, TodoAttachmentInput[]> = {},
  ): Promise<void> {
    await restoreOne(store, parent, null, parentTagIds, attachments)
    for (const k of kids) {
      await restoreOne(store, k, parent.id, [], attachments)
    }
  }
}

/** 删除前抓附件快照（id/exists 不进快照——恢复时由重建行赋予新值） */
export function todoAttachmentSnapshot(
  store: Store,
  ids: readonly number[],
): Record<number, TodoAttachmentInput[]> {
  const out: Record<number, TodoAttachmentInput[]> = {}
  for (const id of ids) {
    const list = store.state.todoAttachments[id]
    if (list?.length) out[id] = list.map(toAttachmentInput)
  }
  return out
}

function toAttachmentInput(a: TodoAttachment): TodoAttachmentInput {
  return {
    kind: a.kind,
    stored_name: a.stored_name,
    src_path: a.src_path,
    file_name: a.file_name,
    mime: a.mime,
    size: a.size,
  }
}

/** 回填单条：顺序有依赖——周期规则要求先有 due_at，标签要在条目存在之后才能关联 */
async function restoreOne(
  store: Store,
  src: Todo,
  parentId: number | null,
  tagIds: readonly number[],
  attachments: Record<number, TodoAttachmentInput[]>,
): Promise<void> {
  const t = await store.createTodo(src.title, parentId, src.created_at)
  // priority 已退役：恢复象限归置（默认 4 不用写）
  if (src.quadrant !== 4) await store.setTodoQuadrant(t.id, src.quadrant)
  if (src.due_at != null || src.remind_at != null) {
    await store.scheduleTodo(t.id, src.due_at, src.remind_at)
  }
  if (src.repeat_mode !== 'once') await store.setTodoRepeat(t.id, repeatInput(src))
  if (src.description) await store.setTodoDescription(t.id, src.description)
  if (src.pinned) await store.setTodoPinned(t.id, true)
  if (tagIds.length) await store.setTodoTags(t.id, [...tagIds])
  const snap = attachments[src.id]
  if (snap?.length) {
    // 重建附件行 + 把 .trash/<旧id> 目录移回新待办桶，然后本地映射刷新
    await tauriApi.restoreTodoAttachments(t.id, src.id, snap)
    await store.refreshTodoAttachments()
  }
  // 周期待办永远不置 done（勾选 = 完成本轮），只有一次性待办需要还原完成态
  if (src.done && src.repeat_mode === 'once') await store.toggleTodo(t.id)
}

/** Todo 的周期字段 → 写入用规则（字段名/口径与后端 RepeatRule 对齐） */
function repeatInput(t: Todo): RepeatRuleInput {
  return {
    mode: t.repeat_mode,
    every: t.repeat_every,
    unit: t.repeat_unit,
    weekdays: t.repeat_weekdays,
    month_day: t.repeat_month_day,
    month_nth: t.repeat_month_nth,
    end_mode: t.repeat_end_mode,
    end_at: t.repeat_end_at,
    count: t.repeat_count,
  }
}
