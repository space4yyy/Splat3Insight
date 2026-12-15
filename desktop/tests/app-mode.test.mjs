import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import test from 'node:test';

const ui = new URL('../ui/', import.meta.url);
const [indexHtml, appCss, appJs] = await Promise.all([
  readFile(new URL('index.html', ui), 'utf8'),
  readFile(new URL('app.css', ui), 'utf8'),
  readFile(new URL('app.js', ui), 'utf8'),
]);

test('index.html pre-applies saved app mode before paint and provides first-open dialog and settings switch', () => {
  assert.match(indexHtml, /localStorage\.getItem\('splat3-app-mode'\)/);
  assert.match(indexHtml, /document\.documentElement\.setAttribute\('data-app-mode', mode\)/);
  assert.ok(indexHtml.includes('id="mode-setup-dialog"'));
  assert.ok(indexHtml.includes('data-mode-choice="standard"'));
  assert.ok(indexHtml.includes('data-mode-choice="simple"'));
  assert.ok(indexHtml.includes('id="mode-setup-confirm"'));
  assert.ok(indexHtml.includes('id="app-mode-switch"'));
  assert.ok(indexHtml.includes('data-app-mode-choice="standard"'));
  assert.ok(indexHtml.includes('data-app-mode-choice="simple"'));
});

test('simple mode hides standard-only navigation items in CSS and restricts views in app.js', () => {
  assert.match(appCss, /:root\[data-app-mode="simple"\] \.nav \[data-standard-only\]/);
  assert.match(appCss, /:root\[data-app-mode="simple"\] \.nav button:not\(\[data-view="obs"\]\):not\(\[data-view="settings"\]\)/);
  assert.match(appJs, /const APP_MODE_KEY = 'splat3-app-mode';/);
  assert.match(appJs, /const SIMPLE_VIEWS = \['obs', 'settings'\];/);
  assert.match(appJs, /if \(isSimpleMode\(\) && !SIMPLE_VIEWS\.includes\(view\)\) view = 'obs';/);
  assert.match(appJs, /obsNav\.textContent = simple \? 'OBS 卡片' : '其他工具';/);
});

test('first-open flow opens mode setup dialog only when no mode is saved yet', () => {
  assert.match(appJs, /const initialSavedMode = savedAppMode\(\);/);
  assert.match(appJs, /applyAppMode\(initialSavedMode \|\| 'standard', \{ persist: false, navigate: false, resizeWindow: Boolean\(initialSavedMode\) \}\);/);
  assert.match(appJs, /if \(!initialSavedMode\) openModeSetupDialog\(\);/);
  assert.match(appJs, /motion\.setupDialog\(modeSetupDialog, \{ canClose: \(\) => false, lightDismiss: false \}\);/);
});

test('simple mode promotes the OBS card preview to the top and keeps controls minimal', () => {
  assert.ok(indexHtml.includes('data-obs-section="preview"'));
  assert.ok(indexHtml.includes('data-obs-section="types"'));
  assert.ok(indexHtml.includes('data-obs-section="url"'));
  assert.ok(indexHtml.includes('data-obs-section="transparency"'));
  assert.ok(indexHtml.includes('class="nav-icon"'));
  assert.match(appCss, /:root\[data-app-mode="simple"\] \.brand-name,/);
  assert.match(appCss, /:root\[data-app-mode="simple"\] \.sidebar-foot,/);
  assert.match(appCss, /:root\[data-app-mode="simple"\] \[data-obs-section="transparency"\],/);
  assert.match(appCss, /:root\[data-app-mode="simple"\] \.obs-layout \{ display: flex; flex-direction: column; align-items: stretch; flex: 1 1 0; min-height: 0; gap: 14px; \}/);
  assert.match(appCss, /:root\[data-app-mode="simple"\] \[data-obs-section="preview"\] \{ order: 1;/);
  assert.match(appCss, /:root\[data-app-mode="simple"\] \.obs-url \{ flex-direction: row; align-items: center; \}/);
  assert.match(appCss, /:root\[data-app-mode="simple"\] \.overlay-preview__scale \{ flex: none; margin: 0 auto; transform-origin: center center; \}/);
  assert.match(appCss, /:root\[data-app-mode="simple"\] \.obs-panel \.card-head \{ display: none; \}/);
  assert.match(appCss, /:root\[data-app-mode="simple"\] \.main:has\(#view-obs:not\(\[hidden\]\)\) > \.topbar \{ display: none; \}/);
  assert.match(appJs, /invoke\('set_window_mode', \{ mode: next \}\)/);
  assert.match(appJs, /const THEME_ICONS = \{/);
  assert.match(appJs, /class: 'account-simple-name'/);
  assert.match(appJs, /const maxScale = simple && !isDefeatCountCard\(preview\.dataset\.card\) \? 2\.5 : 1;/);
});
