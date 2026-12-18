import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import vm from 'node:vm';
import { compileModule } from 'svelte/compiler';
import * as runes from 'svelte/internal/client';
import ts from 'typescript';

// The actual menu state module, with a client that offers one menu and
// records the rows run. No DOM is needed for what a menu holds.
const path = new URL('../src/menu.svelte.ts', import.meta.url);
const plain = ts.transpileModule(readFileSync(path, 'utf8'), {
  compilerOptions: { target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.ESNext },
}).outputText;
const compiled = compileModule(plain, { filename: 'menu.svelte.js', generate: 'client' }).js.code;

const row = (id, label, extra = {}) => ({
  id, label, icon: null, kind: 'item', enabled: true, checked: false, submenu: [], asks: null, ...extra,
});

async function setup(items) {
  const ran = [];
  const handle = {
    client: {
      context_menu: () => JSON.stringify(items),
      menu_action: (id) => {
        ran.push(id);
        return JSON.stringify({ handled: true, copy: null, paste: false });
      },
    },
  };
  const context = vm.createContext({ navigator: {} });
  const dependencies = {
    'svelte/internal/client': {
      ...runes,
      // Svelte only proxies objects from its own realm, not the VM's.
      proxy: (value) => runes.proxy(structuredClone(value)),
    },
    './client': { handle },
    './client.svelte': { refreshViews() {} },
    './machines.svelte': { hidePanel() {}, runPageItem: () => false, spaceMenu: (list) => list },
    './mobile.svelte': { focusTerminal() {}, openSide() {} },
  };
  const module = new vm.SourceTextModule(compiled, { context });
  await module.link((name) => {
    const exports = dependencies[name];
    assert.ok(exports, `unexpected import ${name}`);
    return new vm.SyntheticModule(Object.keys(exports), function () {
      for (const [key, value] of Object.entries(exports)) this.setExport(key, value);
    }, { context });
  });
  await module.evaluate();
  return { api: module.namespace, ran };
}

test('a row that asks opens what it ends over the row itself', async () => {
  const why = 'All running programs in this thread will end.';
  const { api, ran } = await setup([
    row('rename-thread:t1', 'Rename Thread…'),
    row('delete-thread:t1', 'Delete Thread', { asks: why }),
  ]);
  api.openMenu('thread', 't1', 10, 10);
  const [rename, ask] = api.menu.items;
  assert.equal(rename.id, 'rename-thread:t1');
  assert.equal(rename.submenu.length, 0);
  // Picking it runs nothing: it only opens the question.
  assert.equal(ask.id, '');
  assert.equal(ask.label, 'Delete Thread…');
  api.runItem(ask);
  assert.deepEqual(ran, []);
  const [header, confirm] = ask.submenu;
  assert.equal(header.kind, 'header');
  assert.equal(header.label, why);
  assert.equal(confirm.id, 'delete-thread:t1');
  assert.equal(confirm.label, 'Delete Thread');
  assert.ok(!confirm.asks);
  api.runItem(confirm);
  assert.deepEqual(ran, ['delete-thread:t1']);
});

test('a row that does not ask runs at once', async () => {
  const { api, ran } = await setup([row('delete-thread:t1', 'Delete Thread')]);
  api.openMenu('thread', 't1', 10, 10);
  const [item] = api.menu.items;
  assert.equal(item.submenu.length, 0);
  api.runItem(item);
  assert.deepEqual(ran, ['delete-thread:t1']);
});
