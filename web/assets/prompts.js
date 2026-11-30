import { api } from "./api.js";
import { escapeHtml, refreshIcons, toast } from "./ui.js";

export class PromptController {
  constructor({ onRestart }) {
    this.onRestart = onRestart;
    this.current = null;
    this.originalContent = "";
    this.saving = false;
    document.getElementById("prompt-list").addEventListener("click", event => {
      const button = event.target.closest("[data-prompt-id]");
      if (button) this.select(button.dataset.promptId);
    });
    document.getElementById("save-prompt").addEventListener("click", () => this.save());
  }

  async load() {
    const response = await api.get("/prompts");
    const items = response.items.filter(item => ["character", "reply_rules"].includes(item.id));
    document.getElementById("prompt-list").innerHTML = `
      <p class="prompt-category">核心提示词</p>
      ${items.map(item => `<button class="prompt-button" data-prompt-id="${escapeHtml(item.id)}">${escapeHtml(item.name)}</button>`).join("")}
    `;
    const first = items[0];
    if (first) await this.select(first.id);
  }

  async select(promptId) {
    if (this.saving) return;
    if (promptId === this.current) { this.selectionRequest = null; return; }
    const editor = document.getElementById("prompt-content");
    const previousContent = editor.value;
    if (this.current && previousContent !== this.originalContent
      && !window.confirm("当前提示词尚未保存，确定切换吗？")) return;
    const request = Symbol();
    this.selectionRequest = request;
    try {
      const response = await api.get(`/prompts/${encodeURIComponent(promptId)}`);
      if (this.selectionRequest !== request || editor.value !== previousContent) return;
      this.current = promptId;
      document.querySelectorAll(".prompt-button").forEach(button => button.classList.toggle("active", button.dataset.promptId === promptId));
      document.getElementById("prompt-title").textContent = document.querySelector(`[data-prompt-id="${CSS.escape(promptId)}"]`)?.textContent || promptId;
      document.getElementById("prompt-meta").textContent = "核心提示词";
      this.originalContent = response.content;
      editor.value = response.content;
      editor.disabled = false;
      document.getElementById("save-prompt").disabled = false;
    } catch (error) {
      if (this.selectionRequest === request) toast(error.message, true);
    }
  }

  async save() {
    if (this.saving || !this.current) return;
    const button = document.getElementById("save-prompt");
    const editor = document.getElementById("prompt-content");
    this.saving = true;
    this.selectionRequest = null;
    button.disabled = true;
    editor.disabled = true;
    try {
      await api.put(`/prompts/${encodeURIComponent(this.current)}`, { content: editor.value });
      this.onRestart();
    } catch (error) {
      button.disabled = false;
      editor.disabled = false;
      this.saving = false;
      toast(error.message, true);
    }
    refreshIcons();
  }
}
