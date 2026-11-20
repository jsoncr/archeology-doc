// Vista "Mi proyecto": tarjeta con el resumen del proyecto del directorio
// actual y un botón para abrir el dashboard. Sin proyecto: botones para
// inicializar la carpeta o elegir un proyecto registrado.
//
// La tarjeta se regenera entera con cada estado nuevo (es un DOM mínimo);
// el único script enlaza los botones `data-command` con mensajes al host.

import * as crypto from 'crypto';
import * as vscode from 'vscode';
import { language, t } from './i18n';
import { Status } from './types';

/** Comandos que los botones de la tarjeta pueden lanzar. */
const ALLOWED_COMMANDS = new Set(['adoc.dashboard', 'adoc.init', 'adoc.selectProject']);

export class ProjectView implements vscode.WebviewViewProvider {
  private view: vscode.WebviewView | undefined;
  private status: Status | undefined;

  resolveWebviewView(view: vscode.WebviewView): void {
    this.view = view;
    view.onDidDispose(() => {
      this.view = undefined;
    });
    view.webview.options = { enableScripts: true };
    view.webview.html = this.html();
    view.webview.onDidReceiveMessage((msg: { type?: string; command?: string }) => {
      if (msg?.type === 'command' && ALLOWED_COMMANDS.has(String(msg.command))) {
        void vscode.commands.executeCommand(String(msg.command));
      }
    });
  }

  /** Estado nuevo o cambio de idioma: se vuelve a generar la tarjeta. */
  update(status: Status | undefined): void {
    this.status = status;
    if (this.view) {
      this.view.webview.html = this.html();
    }
  }

  private html(): string {
    const nonce = crypto.randomBytes(16).toString('base64');
    const body = this.status ? card(this.status) : emptyCard();
    return `<!doctype html>
<html lang="${language()}">
<head>
<meta charset="utf-8">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'; script-src 'nonce-${nonce}';">
<meta name="viewport" content="width=device-width, initial-scale=1">
<style>
  body { font-family: var(--vscode-font-family); font-size: var(--vscode-font-size); color: var(--vscode-foreground); padding: 0; margin: 0; }
  .card { border: 1px solid var(--vscode-widget-border, var(--vscode-panel-border, transparent)); border-radius: 6px; padding: 10px 12px; margin: 6px; }
  h2 { font-size: 13px; margin: 0 0 2px; }
  .meta { opacity: .75; font-size: 11px; }
  .bar { height: 6px; border-radius: 3px; margin: 8px 0; background: var(--vscode-input-background); overflow: hidden; }
  .bar > div { height: 100%; background: var(--vscode-progressBar-background, var(--vscode-button-background)); }
  ul { list-style: none; padding: 0; margin: 8px 0 10px; }
  li { display: flex; justify-content: space-between; padding: 1px 0; }
  li span { opacity: .8; }
  button { display: block; width: 100%; border: none; border-radius: 4px; padding: 4px 8px; margin-top: 6px; cursor: pointer; font: inherit; }
  .primary { background: var(--vscode-button-background); color: var(--vscode-button-foreground); }
  .primary:hover { background: var(--vscode-button-hoverBackground); }
  .secondary { background: var(--vscode-button-secondaryBackground); color: var(--vscode-button-secondaryForeground); }
  .secondary:hover { background: var(--vscode-button-secondaryHoverBackground); }
  .empty { margin: 2px 0 8px; }
</style>
</head>
<body>
${body}
<script nonce="${nonce}">
  const vscode = acquireVsCodeApi();
  for (const b of document.querySelectorAll('[data-command]')) {
    b.addEventListener('click', () => vscode.postMessage({ type: 'command', command: b.dataset.command }));
  }
</script>
</body>
</html>`;
  }
}

/** Tarjeta con el resumen del proyecto activo. */
function card(s: Status): string {
  const done = s.tasks.filter((x) => x.status === 'done').length;
  const failed = s.tasks.filter((x) => x.status === 'failed').length;
  const open = s.findings.filter((f) => f.state === 'open').length;
  const pending = s.questions.agent.length;
  const progress = Math.max(0, Math.min(100, s.progress));
  const agent = s.agent.model ? `${s.agent.active} (${s.agent.model})` : s.agent.active;
  const rows: [string, string][] = [
    [t('card.tasks'), `${done}/${s.tasks.length}`],
    [t('card.findings'), String(open)],
    [t('card.notes'), String(s.notes.length)],
  ];
  if (pending) {
    rows.push([t('card.questions'), String(pending)]);
  }
  if (failed) {
    rows.push([t('card.failed'), String(failed)]);
  }
  return `<div class="card">
  <h2>${esc(s.project.name)}</h2>
  <div class="meta">${esc(agent)} · ${esc(t('web.profileOf', { profile: s.profile }))} · ${progress}%</div>
  <div class="bar"><div style="width:${progress}%"></div></div>
  <ul>${rows.map(([label, value]) => `<li><span>${esc(label)}</span><b>${esc(value)}</b></li>`).join('')}</ul>
  <button class="primary" data-command="adoc.dashboard">${esc(t('card.dashboard'))}</button>
</div>`;
}

/** Tarjeta vacía: la carpeta actual no es un proyecto de archeology-doc. */
function emptyCard(): string {
  return `<div class="card">
  <p class="empty">${esc(t('card.empty'))}</p>
  <button class="primary" data-command="adoc.init">${esc(t('card.init'))}</button>
  <button class="secondary" data-command="adoc.selectProject">${esc(t('card.pick'))}</button>
</div>`;
}

/** Escapa texto para HTML (contenido y atributos). */
function esc(text: string): string {
  return text.replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[c] as string);
}
