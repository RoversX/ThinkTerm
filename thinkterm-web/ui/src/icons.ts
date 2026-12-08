// The lucide icons the desktop draws its chrome with, inlined as the wasm
// inlined them (thinkterm-web/src/icons.rs): the file verbatim, taking its
// colour from CSS `color` and its size from CSS.

import archive from '../../../third_party/lucide/icons/archive.svg?raw';
import arrowLeft from '../../../third_party/lucide/icons/arrow-left.svg?raw';
import archiveRestore from '../../../third_party/lucide/icons/archive-restore.svg?raw';
import aLargeSmall from '../../../third_party/lucide/icons/a-large-small.svg?raw';
import bell from '../../../third_party/lucide/icons/bell.svg?raw';
import braces from '../../../third_party/lucide/icons/braces.svg?raw';
import contrast from '../../../third_party/lucide/icons/contrast.svg?raw';
import info from '../../../third_party/lucide/icons/info.svg?raw';
import minus from '../../../third_party/lucide/icons/minus.svg?raw';
import notebookTabs from '../../../third_party/lucide/icons/notebook-tabs.svg?raw';
import palette from '../../../third_party/lucide/icons/palette.svg?raw';
import bot from '../../../third_party/lucide/icons/bot.svg?raw';
import check from '../../../third_party/lucide/icons/check.svg?raw';
import chevronDown from '../../../third_party/lucide/icons/chevron-down.svg?raw';
import chevronRight from '../../../third_party/lucide/icons/chevron-right.svg?raw';
import circleAlert from '../../../third_party/lucide/icons/circle-alert.svg?raw';
import circleCheck from '../../../third_party/lucide/icons/circle-check.svg?raw';
import circleX from '../../../third_party/lucide/icons/circle-x.svg?raw';
import circlePlus from '../../../third_party/lucide/icons/circle-plus.svg?raw';
import codeXml from '../../../third_party/lucide/icons/code-xml.svg?raw';
import clipboardPaste from '../../../third_party/lucide/icons/clipboard-paste.svg?raw';
import copy from '../../../third_party/lucide/icons/copy.svg?raw';
import ellipsis from '../../../third_party/lucide/icons/ellipsis.svg?raw';
import eye from '../../../third_party/lucide/icons/eye.svg?raw';
import folderTree from '../../../third_party/lucide/icons/folder-tree.svg?raw';
import folder from '../../../third_party/lucide/icons/folder.svg?raw';
import folderOpen from '../../../third_party/lucide/icons/folder-open.svg?raw';
import folderPlus from '../../../third_party/lucide/icons/folder-plus.svg?raw';
import globe from '../../../third_party/lucide/icons/globe.svg?raw';
import keyRound from '../../../third_party/lucide/icons/key-round.svg?raw';
import keyboard from '../../../third_party/lucide/icons/keyboard.svg?raw';
import link2 from '../../../third_party/lucide/icons/link-2.svg?raw';
import network from '../../../third_party/lucide/icons/network.svg?raw';
import server from '../../../third_party/lucide/icons/server.svg?raw';
import shieldAlert from '../../../third_party/lucide/icons/shield-alert.svg?raw';
import unplug from '../../../third_party/lucide/icons/unplug.svg?raw';
import download from '../../../third_party/lucide/icons/download.svg?raw';
import grid2x2 from '../../../third_party/lucide/icons/grid-2x2.svg?raw';
import house from '../../../third_party/lucide/icons/house.svg?raw';
import languages from '../../../third_party/lucide/icons/languages.svg?raw';
import layers from '../../../third_party/lucide/icons/layers.svg?raw';
import loaderCircle from '../../../third_party/lucide/icons/loader-circle.svg?raw';
import mail from '../../../third_party/lucide/icons/mail.svg?raw';
import maximize2 from '../../../third_party/lucide/icons/maximize-2.svg?raw';
import minimize2 from '../../../third_party/lucide/icons/minimize-2.svg?raw';
import mouse from '../../../third_party/lucide/icons/mouse.svg?raw';
// `package` is a reserved word.
import packageIcon from '../../../third_party/lucide/icons/package.svg?raw';
import panelLeft from '../../../third_party/lucide/icons/panel-left.svg?raw';
import panelLeftOpen from '../../../third_party/lucide/icons/panel-left-open.svg?raw';
import panelRight from '../../../third_party/lucide/icons/panel-right.svg?raw';
import panelRightOpen from '../../../third_party/lucide/icons/panel-right-open.svg?raw';
import pencil from '../../../third_party/lucide/icons/pencil.svg?raw';
import pin from '../../../third_party/lucide/icons/pin.svg?raw';
import pinOff from '../../../third_party/lucide/icons/pin-off.svg?raw';
import plus from '../../../third_party/lucide/icons/plus.svg?raw';
import rotateCcw from '../../../third_party/lucide/icons/rotate-ccw.svg?raw';
import rotateCw from '../../../third_party/lucide/icons/rotate-cw.svg?raw';
import scale from '../../../third_party/lucide/icons/scale.svg?raw';
import search from '../../../third_party/lucide/icons/search.svg?raw';
import settings from '../../../third_party/lucide/icons/settings.svg?raw';
import slidersHorizontal from '../../../third_party/lucide/icons/sliders-horizontal.svg?raw';
import squareSplitHorizontal from '../../../third_party/lucide/icons/square-split-horizontal.svg?raw';
import squareSplitVertical from '../../../third_party/lucide/icons/square-split-vertical.svg?raw';
import squareTerminal from '../../../third_party/lucide/icons/square-terminal.svg?raw';
import trash2 from '../../../third_party/lucide/icons/trash-2.svg?raw';
import x from '../../../third_party/lucide/icons/x.svg?raw';
import zoomIn from '../../../third_party/lucide/icons/zoom-in.svg?raw';
import zoomOut from '../../../third_party/lucide/icons/zoom-out.svg?raw';
// What a plugin's panel is shown by in the selector (thinkterm-plugin-panel
// ICONS), the puzzle piece for any other.
import activity from '../../../third_party/lucide/icons/activity.svg?raw';
import bug from '../../../third_party/lucide/icons/bug.svg?raw';
import calendar from '../../../third_party/lucide/icons/calendar.svg?raw';
import chartCandlestick from '../../../third_party/lucide/icons/chart-candlestick.svg?raw';
import chartLine from '../../../third_party/lucide/icons/chart-line.svg?raw';
import cpu from '../../../third_party/lucide/icons/cpu.svg?raw';
import database from '../../../third_party/lucide/icons/database.svg?raw';
import gauge from '../../../third_party/lucide/icons/gauge.svg?raw';
import gitBranch from '../../../third_party/lucide/icons/git-branch.svg?raw';
import gitCompare from '../../../third_party/lucide/icons/git-compare.svg?raw';
import listTodo from '../../../third_party/lucide/icons/list-todo.svg?raw';
import puzzle from '../../../third_party/lucide/icons/puzzle.svg?raw';
// The Agents panel's marks, the desktop's (lobe-icons, as
// `agent_status::brand_icon` picks them): Claude, Copilot, Kimi and Soul in
// their own colours, the others single-colour (`fill="currentColor"`), as
// their makers publish them.
import brandClaude from '../../../third_party/lobe-icons/claude-color.svg?raw';
import brandCodeBuddy from '../../../third_party/lobe-icons/codebuddy.svg?raw';
import brandCopilot from '../../../third_party/lobe-icons/copilot-color.svg?raw';
import brandKimi from '../../../third_party/lobe-icons/kimi-color.svg?raw';
import brandKimiMono from '../../../third_party/lobe-icons/kimi.svg?raw';
import brandCodex from '../../../third_party/lobe-icons/openai.svg?raw';
import brandCursor from '../../../third_party/lobe-icons/cursor.svg?raw';
import brandDevin from '../../../third_party/lobe-icons/devin.svg?raw';
import brandGrok from '../../../third_party/lobe-icons/grok.svg?raw';
import brandOpenCode from '../../../third_party/lobe-icons/opencode.svg?raw';
import brandPi from '../../../third_party/lobe-icons/pi.svg?raw';
import brandSoul from '../../../thinkterm-tab-icons/glyphs/soul-mark.svg?raw';

export {
  archive,
  arrowLeft,
  download,
  keyRound,
  keyboard,
  link2,
  network,
  server,
  shieldAlert,
  unplug,
  archiveRestore,
  aLargeSmall,
  bell,
  bot,
  braces,
  check,
  chevronDown,
  chevronRight,
  circleAlert,
  circleCheck,
  circleX,
  circlePlus,
  clipboardPaste,
  codeXml,
  contrast,
  copy,
  ellipsis,
  eye,
  folder,
  folderOpen,
  folderTree,
  gitBranch,
  globe,
  grid2x2,
  folderPlus,
  house,
  info,
  languages,
  layers,
  loaderCircle,
  mail,
  maximize2,
  minimize2,
  minus,
  mouse,
  notebookTabs,
  packageIcon,
  palette,
  panelLeft,
  panelLeftOpen,
  panelRight,
  panelRightOpen,
  pencil,
  pin,
  pinOff,
  plus,
  puzzle,
  rotateCcw,
  rotateCw,
  scale,
  search,
  settings,
  slidersHorizontal,
  squareSplitHorizontal,
  squareSplitVertical,
  squareTerminal,
  trash2,
  x,
  zoomIn,
  zoomOut,
};

// The menus name their icon the way lucide does (thinkterm-web/src/menu.rs),
// so a row's `icon` is looked up here rather than matched on in the markup.
const BY_NAME: Record<string, string> = {
  palette,
  minus,
  info,
  bell,
  archive,
  'archive-restore': archiveRestore,
  bot,
  check,
  'chevron-down': chevronDown,
  'chevron-right': chevronRight,
  'circle-alert': circleAlert,
  'circle-check': circleCheck,
  'circle-x': circleX,
  'circle-plus': circlePlus,
  'clipboard-paste': clipboardPaste,
  copy,
  ellipsis,
  eye,
  folder,
  'folder-open': folderOpen,
  'folder-plus': folderPlus,
  'folder-tree': folderTree,
  'notebook-tabs': notebookTabs,
  'code-xml': codeXml,
  globe,
  'grid-2x2': grid2x2,
  house,
  languages,
  layers,
  'loader-circle': loaderCircle,
  mail,
  'maximize-2': maximize2,
  'minimize-2': minimize2,
  'panel-left': panelLeft,
  'panel-right': panelRight,
  pencil,
  pin,
  'pin-off': pinOff,
  plus,
  'rotate-ccw': rotateCcw,
  search,
  settings,
  'sliders-horizontal': slidersHorizontal,
  'square-split-horizontal': squareSplitHorizontal,
  'square-split-vertical': squareSplitVertical,
  'square-terminal': squareTerminal,
  'trash-2': trash2,
  x,
  'zoom-in': zoomIn,
  'zoom-out': zoomOut,
  network,
  server,
};

/** A lucide icon by its name; nothing for a name the page has not inlined. */
export function iconByName(name: string): string | undefined {
  return BY_NAME[name] ?? PANEL_ICONS[name];
}

const PANEL_ICONS: Record<string, string> = {
  activity,
  bug,
  calendar,
  'chart-candlestick': chartCandlestick,
  'chart-line': chartLine,
  cpu,
  database,
  gauge,
  'git-branch': gitBranch,
  'git-compare': gitCompare,
  'list-todo': listTodo,
  puzzle,
};

// An agent row names its mark the way `agents.rs` does: a brand when the
// page has one, `bot` otherwise. Kept apart from `BY_NAME` above, which is
// lucide's names and nothing else. Kimi's coloured mark is a white glyph
// that all but vanishes on a light page, so it comes with its single-colour
// one and the theme shows one of the two (tokens.css), as on the desktop.
const AGENT_ICONS: Record<string, string> = {
  'brand-claude': brandClaude,
  'brand-codebuddy': brandCodeBuddy,
  'brand-copilot': brandCopilot,
  'brand-kimi': `<span class="dark-only">${brandKimi}</span><span class="light-only">${brandKimiMono}</span>`,
  'brand-codex': brandCodex,
  'brand-cursor': brandCursor,
  'brand-devin': brandDevin,
  'brand-grok': brandGrok,
  'brand-opencode': brandOpenCode,
  'brand-pi': brandPi,
  'brand-soul': brandSoul,
  bot,
};

let copies = 0;

/** An agent row's icon by its name; the bot for one the page has not inlined.
    Every copy gets ids of its own: Copilot's gradients are referenced by
    id, which resolves to the first in the page, and that one may be in a
    list that is hidden. */
export function agentIcon(name: string): string {
  const svg = AGENT_ICONS[name] ?? bot;
  if (!svg.includes(' id="')) return svg;
  const n = ++copies;
  return svg.replace(/ id="([^"]+)"/g, ` id="$1-${n}"`).replace(/url\(#([^)]+)\)/g, `url(#$1-${n})`);
}
