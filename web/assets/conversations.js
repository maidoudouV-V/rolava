import { api } from "./api.js";
import { escapeHtml, formatTime, initial, openDialog, refreshIcons, toast } from "./ui.js";

export function needsGroupName(item) {
  return item?.kind === "group" && (!item.title || item.title === item.source_id || item.title === `QQ ${item.source_id}`);
}

function updateGroupNames(items, names) {
  let changed = false;
  for (const item of items) {
    const name = needsGroupName(item) && names[item.source_id];
    if (name) {
      item.title = name;
      changed = true;
    }
  }
  return changed;
}

export class ConversationsController {
  constructor() {
    this.kind = "all";
    this.cursor = null;
    this.items = [];
    this.selectedId = null;
    this.pollingMessages = false;
    document.getElementById("conversation-filters").addEventListener("click", event => {
      const button = event.target.closest("[data-kind]");
      if (!button || button.classList.contains("active")) return;
      document.querySelectorAll("#conversation-filters button").forEach(item => item.classList.toggle("active", item === button));
      this.kind = button.dataset.kind; this.load(true);
    });
    document.getElementById("conversation-list").addEventListener("click", event => {
      const row = event.target.closest("[data-conversation-id]");
      if (row) this.select(Number(row.dataset.conversationId));
    });
    document.getElementById("load-conversations").addEventListener("click", () => this.load(false));
    document.getElementById("conversation-detail").addEventListener("click", event => this.handleDetailAction(event));
    this.messagePollTimer = window.setInterval(() => this.pollMessages(), 1500);
  }

  async load(reset = true) {
    if (!reset && (this.listRequest || !this.cursor)) return;
    const request = Symbol();
    this.listRequest = request;
    const query = new URLSearchParams({ kind: this.kind, limit: "30" });
    if (!reset) query.set("cursor", this.cursor);
    const more = document.getElementById("load-conversations");
    more.disabled = true;
    try {
      const response = await api.get(`/conversations?${query}`);
      if (this.listRequest !== request) return;
      this.items = reset ? response.items : [...this.items, ...response.items];
      this.cursor = response.next_cursor;
      for (const [kind, count] of Object.entries(response.counts)) {
        const element = document.querySelector(`#conversation-filters [data-kind="${kind}"] span`);
        if (element) element.textContent = count;
      }
      this.renderList();
      more.hidden = !this.cursor;
    } catch (error) {
      if (this.listRequest !== request) return;
      if (reset) {
        this.items = [];
        this.cursor = null;
        this.renderList();
        more.hidden = true;
      }
      toast(error.message, true);
    } finally {
      if (this.listRequest === request) {
        this.listRequest = null;
        more.disabled = false;
      }
    }
  }

  renderList() {
    const container = document.getElementById("conversation-list");
    if (!this.items.length) { container.innerHTML = '<div class="empty">当前没有会话</div>'; return; }
    container.innerHTML = this.items.map(item => `<button class="conversation-row ${item.id === this.selectedId ? "active" : ""}" data-conversation-id="${item.id}">
      <span class="avatar ${item.kind === "direct" ? "direct" : ""}">${escapeHtml(initial(item.title))}</span>
      <span><strong>${escapeHtml(item.title)}</strong><small>${escapeHtml(item.latest_sender_name ? `${item.latest_sender_name}：${item.latest_content || ""}` : item.latest_content || "暂无消息")}</small></span>
      <span>${item.latest_message_at ? `<time>${formatTime(item.latest_message_at)}</time>` : ""}</span>
    </button>`).join("");
  }

  async refreshMissingGroupNames() {
    const missing = new Set([...this.items, this.detailData?.conversation].filter(needsGroupName).map(item => item.source_id));
    if (!missing.size) return;

    const names = Object.create(null);
    const query = new URLSearchParams({ kind: "group", limit: "100" });
    do {
      const page = await api.get(`/conversations?${query}`);
      for (const item of page.items) {
        if (!needsGroupName(item) && missing.delete(item.source_id)) names[item.source_id] = item.title;
      }
      if (!page.next_cursor) break;
      query.set("cursor", page.next_cursor);
    } while (missing.size);

    if (updateGroupNames(this.items, names)) this.renderList();
    const conversation = this.detailData?.conversation;
    if (conversation && updateGroupNames([conversation], names)) {
      const identity = document.querySelector("#conversation-detail .detail-identity");
      identity.querySelector("h2").textContent = conversation.title;
      identity.querySelector(".avatar").textContent = initial(conversation.title);
    }
  }

  async select(id) {
    const request = Symbol();
    this.detailRequest = request;
    this.selectedId = id; this.renderList();
    this.detailData = null;
    const detail = document.getElementById("conversation-detail");
    detail.innerHTML = '<div class="empty detail-empty"><span class="spinner"></span>正在读取会话</div>';
    try {
      const conversationRequest = api.get(`/conversations/${id}`);
      const optional = (path, key = "items") => api.get(`/conversations/${id}/${path}`)
        .catch(error => ({ [key]: [], error: error.message }));
      const [conversation, messages, users, groups, tasks] = await Promise.all([
        conversationRequest,
        api.get(`/conversations/${id}/messages`),
        optional("user-memories", "users"),
        conversationRequest.then(conversation => conversation.kind === "group" ? optional("group-memories") : { items: [] }),
        optional("scheduled-tasks"),
      ]);
      if (this.detailRequest !== request) return;
      this.detailData = { conversation, messages, users, groups, tasks };
      this.renderDetail();
    } catch (error) {
      if (this.detailRequest === request) detail.innerHTML = `<div class="empty detail-empty"><strong>会话读取失败</strong><span>${escapeHtml(error.message)}</span></div>`;
    }
  }

  renderDetail() {
    const { conversation } = this.detailData;
    const title = conversation.title || conversation.source_id;
    document.getElementById("conversation-detail").innerHTML = `
      <header class="detail-header"><div class="detail-identity"><span class="avatar ${conversation.kind === "direct" ? "direct" : ""}">${escapeHtml(initial(title))}</span><div><h2>${escapeHtml(title)}</h2><p>${conversation.kind === "group" ? `群聊${conversation.member_count != null ? ` · ${conversation.member_count} 位成员` : ""}` : "私聊"} · QQ ${escapeHtml(conversation.source_id)}</p></div></div></header>
      <nav class="detail-tabs"><button class="active" data-tab="messages">聊天记录</button><button data-tab="users">用户记忆</button>${conversation.kind === "group" ? '<button data-tab="groups">群记忆</button>' : ""}<button data-tab="tasks">定时任务</button></nav>
      <div class="detail-body">
        <section class="tab-panel active" data-panel="messages">${this.messagesHtml()}</section>
        <section class="tab-panel" data-panel="users">${this.userMemoriesHtml()}</section>
        ${conversation.kind === "group" ? `<section class="tab-panel" data-panel="groups">${this.groupMemoriesHtml()}</section>` : ""}
        <section class="tab-panel" data-panel="tasks">${this.tasksHtml()}</section>
      </div>`;
    this.bindDetailTabs();
    refreshIcons();
    requestAnimationFrame(() => {
      const body = document.querySelector("#conversation-detail .detail-body");
      if (body) body.scrollTop = body.scrollHeight;
    });
  }

  messagesHtml() {
    const { items, summaries } = this.detailData.messages;
    const summaryHtml = summaries.length ? `<section class="chat-summaries"><h3>已压缩的历史消息</h3>${summaries.map(summary => `<article><h4>${escapeHtml(summary.heading)}</h4><p>${escapeHtml(summary.content)}</p></article>`).join("")}</section>` : "";
    return `${summaryHtml}<div class="panel-toolbar"><h3>当前聊天窗口消息 · ${items.length} 条</h3></div>${items.length ? `<div class="chat-list">${items.map(message => this.messageHtml(message)).join("")}</div>` : '<div class="empty">暂无聊天记录</div>'}`;
  }

  messageHtml(message) {
    return `<article class="chat-message ${message.is_bot ? "bot" : ""}" data-message-id="${message.id}"><span class="avatar">${escapeHtml(initial(message.sender_name))}</span><div class="chat-copy"><div class="chat-author">${escapeHtml(message.sender_name)} · ${formatTime(message.timestamp, true)}</div><div class="chat-bubble">${escapeHtml(message.content || "[非文本消息]")}</div></div></article>`;
  }

  async pollMessages() {
    const id = this.selectedId;
    const detailData = this.detailData;
    const messages = detailData?.messages;
    const messagesTabActive = document.querySelector('#conversation-detail [data-tab="messages"]')?.classList.contains("active");
    if (!api.token || document.hidden || !id || !messages || this.pollingMessages || !document.getElementById("page-conversations").classList.contains("active") || !messagesTabActive) return;

    this.pollingMessages = true;
    try {
      const response = await api.get(`/conversations/${id}/messages`);
      if (this.selectedId !== id || this.detailData !== detailData) return;
      if (JSON.stringify(response) === JSON.stringify(messages)) return;

      const panel = document.querySelector('#conversation-detail [data-panel="messages"]');
      const body = document.querySelector("#conversation-detail .detail-body");
      const shouldFollow = body && body.scrollHeight - body.scrollTop - body.clientHeight < 80;
      const anchor = body && Array.from(panel?.querySelectorAll("[data-message-id]") || []).find(node => node.getBoundingClientRect().bottom > body.getBoundingClientRect().top);
      const anchorTop = anchor?.getBoundingClientRect().top;
      this.detailData.messages = response;
      if (panel) panel.innerHTML = this.messagesHtml();
      if (shouldFollow && body) {
        body.scrollTop = body.scrollHeight;
      } else if (anchor && body) {
        const replacement = panel?.querySelector(`[data-message-id="${anchor.dataset.messageId}"]`);
        if (replacement) body.scrollTop += replacement.getBoundingClientRect().top - anchorTop;
      }
      const latest = response.items[response.items.length - 1];
      const previousLatest = messages.items[messages.items.length - 1];
      if (latest && JSON.stringify(latest) !== JSON.stringify(previousLatest)) this.updateSelectedConversation(latest);
    } catch (_) {
      // 短暂网络错误交给下一轮轮询恢复，鉴权失效仍由统一 API 客户端处理。
    } finally {
      this.pollingMessages = false;
    }
  }

  updateSelectedConversation(message) {
    const item = this.items.find(conversation => conversation.id === this.selectedId);
    if (!item) return;
    item.latest_sender_name = message.sender_name;
    item.latest_content = message.content;
    item.latest_message_at = message.timestamp;
    this.items = [item, ...this.items.filter(conversation => conversation !== item)];
    this.renderList();
  }

  userMemoriesHtml() {
    const data = this.detailData.users;
    if (data.error) return `<div class="panel-toolbar"><h3>已保存的用户记忆</h3></div><div class="empty"><strong>群成员读取失败</strong><span>${escapeHtml(data.error)}</span></div>`;
    const withMemories = data.users.filter(user => user.memory);
    return `<div class="panel-toolbar"><h3>已保存的用户记忆${data.stale ? "（使用缓存成员）" : ""}</h3><button class="button small" data-add-user-memory><i data-lucide="plus"></i>添加</button></div>
      <div class="memory-stack">${withMemories.length ? withMemories.map(user => `<div><div class="member-heading"><span class="avatar">${escapeHtml(initial(user.card || user.nickname))}</span><div><strong>${escapeHtml(user.card || user.nickname || user.user_id)}</strong><small>QQ ${escapeHtml(user.user_id)}</small></div></div>${this.entityHtml(user.memory.content, "个人记忆", "user", { id: user.user_id, userId: user.user_id, meta: `最后更新：${user.memory.updated_date}` })}</div>`).join("") : '<div class="empty">当前群成员没有已保存的用户记忆</div>'}</div>`;
  }

  groupMemoriesHtml() {
    const { error, items } = this.detailData.groups;
    if (error) return `<div class="empty"><strong>群记忆读取失败</strong><span>${escapeHtml(error)}</span></div>`;
    return `<div class="panel-toolbar"><h3>当前会话群记忆</h3><button class="button small" data-add-group><i data-lucide="plus"></i>添加</button></div><div class="memory-stack">${items.length ? items.map(memory => this.entityHtml(memory.content, memory.title, "group", { id: memory.id, retention: memory.remaining_days || 1, meta: `最后更新：${memory.updated_date} · ` + (memory.permanent ? "长期（永不过期）" : memory.expiring ? "即将遗忘" : `剩余 ${memory.remaining_days} 天`) })).join("") : '<div class="empty">当前没有群记忆</div>'}</div>`;
  }

  tasksHtml() {
    const { error, items } = this.detailData.tasks;
    if (error) return `<div class="empty"><strong>定时任务读取失败</strong><span>${escapeHtml(error)}</span></div>`;
    return `<div class="panel-toolbar"><h3>运行中的定时任务</h3><button class="button small" data-add-task><i data-lucide="plus"></i>添加</button></div><div class="task-stack">${items.length ? items.map(task => this.entityHtml(task.instruction, task.title, "task", { id: task.id, schedule: task.schedule, meta: `${task.schedule} · 下次 ${formatTime(task.next_run_at, true)}` })).join("") : '<div class="empty">当前没有定时任务</div>'}</div>`;
  }

  entityHtml(content, title, type, data = {}) {
    return `<article class="entity-item"><div><h4>${escapeHtml(title)}</h4>${data.meta ? `<small>${escapeHtml(data.meta)}</small>` : ""}<p>${escapeHtml(content)}</p></div><div class="entity-actions"><button data-edit="${type}" data-id="${escapeHtml(data.id ?? title)}" data-user-id="${escapeHtml(data.userId || "")}" title="编辑"><i data-lucide="pencil"></i></button><button data-delete="${type}" data-id="${escapeHtml(data.id ?? title)}" data-user-id="${escapeHtml(data.userId || "")}" title="删除"><i data-lucide="trash-2"></i></button></div></article>`;
  }

  bindDetailTabs() {
    const root = document.getElementById("conversation-detail");
    root.querySelector(".detail-tabs").addEventListener("click", event => {
      const button = event.target.closest("[data-tab]"); if (!button) return;
      root.querySelectorAll("[data-tab]").forEach(item => item.classList.toggle("active", item === button));
      root.querySelectorAll("[data-panel]").forEach(panel => panel.classList.toggle("active", panel.dataset.panel === button.dataset.tab));
    });
  }

  async handleDetailAction(event) {
    const addUser = event.target.closest("[data-add-user-memory]"); if (addUser) return this.editUserMemory();
    const addGroup = event.target.closest("[data-add-group]"); if (addGroup) return this.editGroupMemory();
    const addTask = event.target.closest("[data-add-task]"); if (addTask) return this.editTask();
    const edit = event.target.closest("[data-edit]");
    if (edit) return this.editEntity(edit.dataset.edit, edit.dataset.id, edit.dataset.userId);
    const remove = event.target.closest("[data-delete]");
    if (remove) return this.deleteEntity(remove.dataset.delete, remove.dataset.id, remove.dataset.userId);
  }

  async editEntity(type, id, userId) {
    if (type === "user") {
      const user = this.detailData.users.users.find(item => item.user_id === userId);
      return this.editUserMemory(user);
    }
    if (type === "group") return this.editGroupMemory(this.detailData.groups.items.find(item => String(item.id) === id));
    if (type === "task") return this.editTask(this.detailData.tasks.items.find(item => item.id === id));
  }

  async editUserMemory(user = null) {
    const conversationId = this.selectedId;
    const members = this.detailData.users.users;
    if (!members.length) return toast("当前没有可选择的会话成员", true);
    const users = user ? [user] : members.filter(item => !item.memory);
    if (!users.length) return toast("所有会话成员已有记忆，请使用编辑按钮修改", true);
    const memory = user?.memory;
    const values = await openDialog({ title: memory ? "修改用户记忆" : "添加用户记忆", eyebrow: "USER MEMORY", fields: [
      { name: "user_id", label: "用户", type: "select", value: user?.user_id || users[0].user_id, options: users.map(item => ({ value: item.user_id, label: `${item.card || item.nickname || item.user_id} (${item.user_id})` })) },
      { name: "content", label: "完整个人记忆（最多 500 字）", type: "textarea", value: memory?.content || "", rows: 5, maxChars: 500 },
    ]});
    if (!values) return;
    try {
      await api.put(`/conversations/${conversationId}/users/${encodeURIComponent(values.user_id)}/memory`, { content: values.content });
      toast("用户记忆已保存");
      if (this.selectedId === conversationId) await this.select(conversationId);
    } catch (error) { toast(error.message, true); }
  }

  async editGroupMemory(memory = null) {
    const conversationId = this.selectedId;
    const values = await openDialog({ title: memory ? "修改群记忆" : "添加群记忆", eyebrow: "GROUP MEMORY", fields: [
      { name: "title", label: "标题", value: memory?.title || "" },
      { name: "content", label: "内容", type: "textarea", value: memory?.content || "", rows: 6 },
      { name: "retention_days", label: memory ? "新的保留天数（留空保持期限，0 为永不过期）" : "保留天数（0 为永不过期）", type: "number", value: memory ? "" : 30, required: !memory, min: 0, max: 365 },
    ]});
    if (!values) return;
    if (values.retention_days === "") delete values.retention_days;
    else values.retention_days = Number(values.retention_days);
    try {
      if (memory) await api.put(`/conversations/${conversationId}/group-memories/${memory.id}`, values);
      else await api.post(`/conversations/${conversationId}/group-memories`, values);
      toast("群记忆已保存");
      if (this.selectedId === conversationId) await this.select(conversationId);
    } catch (error) { toast(error.message, true); }
  }

  async editTask(task = null) {
    const conversationId = this.selectedId;
    const values = await openDialog({ title: task ? "修改定时任务" : "添加定时任务", eyebrow: "SCHEDULED TASK", fields: [
      { name: "title", label: "标题", value: task?.title || "" },
      { name: "schedule", label: "时间表达式", value: task?.schedule || "at:" },
      { name: "instruction", label: "任务说明", type: "textarea", value: task?.instruction || "", rows: 6 },
    ]});
    if (!values) return;
    try {
      if (task) await api.put(`/conversations/${conversationId}/scheduled-tasks/${encodeURIComponent(task.id)}`, values);
      else await api.post(`/conversations/${conversationId}/scheduled-tasks`, values);
      toast("定时任务已保存");
      if (this.selectedId === conversationId) await this.select(conversationId);
    } catch (error) { toast(error.message, true); }
  }

  async deleteEntity(type, id, userId) {
    const conversationId = this.selectedId;
    if (!window.confirm(type === "user" ? "确认清空该用户的全部个人记忆？此操作无法撤销。" : "确认删除这条内容？此操作无法撤销。")) return;
    try {
      if (type === "user") await api.delete(`/conversations/${conversationId}/users/${encodeURIComponent(userId)}/memory`);
      if (type === "group") await api.delete(`/conversations/${conversationId}/group-memories/${id}`);
      if (type === "task") await api.delete(`/conversations/${conversationId}/scheduled-tasks/${encodeURIComponent(id)}`);
      toast("已删除");
      if (this.selectedId === conversationId) await this.select(conversationId);
    } catch (error) { toast(error.message, true); }
  }
}
