// The mod's own tests, with Claude Code and the bridge stood in for: they
// run on any system, what the mod does only on Windows too.
//   claude plugin test thinkterm-agent-chat/claude/thinkterm-chat
import { expect, mock, test } from 'claude-code/testing'

const PID = '41'
const WINDOWS = { OS: 'Windows_NT', USERPROFILE: 'C:\\Users\\me', SystemRoot: 'C:\\WINDOWS' }
const LINUX = { HOME: '/home/me' }
/** ThinkTerm's chat folder on each, one kind of slash in it. */
const ON_WINDOWS = 'C:/Users/me/.local/state/thinkterm/agent-chat'
const ON_LINUX = '/home/me/.local/state/thinkterm/agent-chat'
const KEY = '0123456789abcdef'.repeat(4)
const key = Uint8Array.from(KEY.match(/../g) ?? [], (byte) => parseInt(byte, 16))
/** The note the mod leaves there, and the file of a bridge with a port. */
const NOTE = `${ON_WINDOWS}/claude-${PID}.json`
const PORT_FILE = `${ON_WINDOWS}/claude-${PID}-9.port`
const portFile = (socket: string | null = null, port = 4321) => JSON.stringify({ port, socket, key: KEY })
const A_PORT = { [PORT_FILE]: portFile() }
const PORT = '127.0.0.1:4321'
const SOCKET = 'C:\\Users\\me\\.local\\state\\thinkterm\\agent-chat\\claude-41-9.unix'
/** The socket of a bridge elsewhere, which only this person opens. */
const ON_SOCKET = `${ON_LINUX}/claude-${PID}-9.sock`
const A_SOCKET = { [ON_SOCKET]: '' }
const SESSION = { cwd: '/w', surface: 'terminal', isInteractive: true } as const

/** A request the mod made: `way` is the port or the socket it went to. */
type Asked = { method: string; path: string; way: string; headers: Record<string, string>; body: string }
type Answer = { status: number; ok: boolean; headers: Record<string, string>; text: string }
type Options = {
  /** Answers a request in the bridge's place, or throws where nothing does. */
  instead?: (asked: Asked) => Answer | undefined | Promise<Answer | undefined>
  /** The bridge is of a ThinkTerm from before posts came in parts. */
  older?: boolean
  commands?: string[]
  modelOptions?: string[]
  modelCommandError?: string
  denyModel?: (name: string) => string | undefined
  /** Why another hook of the session's turns a prompt away, where one does;
   * throws where Claude Code itself does. */
  drops?: (text: string) => string | undefined
  /** What the person's own hooks answer a permission prompt, where they do. */
  theirs?: (e: any) => any
}

/** A path as the mod said it. Elsewhere than on Windows, Claude Code takes
 * one that starts with a drive for one in the mod's own folder. */
function said(path: string): string {
  return path.slice(Math.max(0, path.search(/[A-Za-z]:[\\/]/))).replaceAll('\\', '/')
}

async function sha256(first: Uint8Array, second: Uint8Array): Promise<Uint8Array> {
  const whole = new Uint8Array(first.length + second.length)
  whole.set(first)
  whole.set(second, first.length)
  return new Uint8Array(await crypto.subtle.digest('SHA-256', whole))
}

/** HMAC-SHA256 as RFC 2104 has it, under a key of 64 bytes at most. */
async function hmac(key: Uint8Array, what: string): Promise<string> {
  const block = (pad: number) => {
    const bytes = new Uint8Array(64).fill(pad)
    key.forEach((byte, at) => (bytes[at] = byte ^ pad))
    return bytes
  }
  const inner = await sha256(block(0x36), new TextEncoder().encode(what))
  const outer = await sha256(block(0x5c), inner)
  return [...outer].map((byte) => (byte + 256).toString(16).slice(1)).join('')
}

/** What is beneath the mod: a session in a ThinkTerm pane, `files` on the
 * disk, and a bridge that has the key and does as `host/claude.rs` does. */
function world(on: any, env: Record<string, string>, files: Record<string, string> = {}, { instead, older, commands = [], modelOptions = [], modelCommandError, denyModel, drops, theirs }: Options = {}) {
  const clock = mock.clock(on)
  const disk = new Map(Object.entries(files))
  const asked: Asked[] = []
  /** What a bridge was told, and what it has the mod do. */
  const events: any[] = []
  let ops: { seq: number; op: any; out: boolean }[] = []
  let counted = 0
  const answers = new Map<string, any>()
  /** The bridges that end, by the way to them. */
  const closing = new Set<string>()
  const posts = new Map<string, string>()
  /** The file that says each port, by the port. */
  const doors = new Map<string, string>()
  let changes: (() => void)[] = []
  const changed = () => {
    for (const heard of changes.splice(0)) heard()
  }
  /** The programs started, and what ends the running ones. */
  const ran: string[][] = []
  const ends: (() => void)[] = []
  /** What was done in the session, in that order, and what it waits for. */
  const did: string[] = []
  const held = new Map<string, Promise<void>>()
  const prompts: string[] = []
  const rows: any[] = []

  mock.env(on, { WEZTERM_PANE: '7', ...env })
  on('session.start', (_: any, e: any) => ({ cwd: e.cwd }))
  let session = 'one'
  on('session.id', () => ({ value: session }))
  on('session.cwd', () => ({ value: '/w' }))
  on('session.version', () => ({ value: { version: '2.1.354', base: '2.1.354' } }))
  on('session.info', () => ({ value: { transcriptPath: '', state: { status: 'waiting' } } }))
  on('session.messages', async () => {
    const value = rows.slice()
    await held.get('history')
    return { value }
  })
  let model = 'claude'
  on('session.model', () => ({ value: model }))
  on('session.usage', () => ({ value: { startedAt: 0, context: {}, rateLimits: [], cost: {} } }))
  on('command.list', async () => {
    await held.get('list')
    return { value: commands.map((name) => ({ name, description: '', source: 'builtin' })) }
  })
  on('command.run', async (_: any, e: any) => {
    did.push(`/${e.command} ${e.args}`.trim())
    await held.get(e.command)
    if (e.command === 'model' && modelCommandError) return { text: modelCommandError }
    if (e.command === 'model') model = modelOptions.find(name => name === e.args.toLowerCase()) ?? e.args
    return { text: '' }
  })
  on('config.list', () => ({ value: [{ key: 'model', value: model, options: modelOptions }] }))
  on('config.set', async (_: any, e: any) => {
    await held.get(e.key)
    const deny = e.key === 'model' && denyModel?.(e.value)
    if (deny) return { deny }
    if (e.key === 'model') model = e.value
    did.push(`${e.key}=${e.value}`)
    return { value: e.value }
  })
  on('prompt.submit', async (_: any, e: any) => {
    // The plugin runtime itself rejects leading slashes before this hook.
    const drop = drops?.(e.text)
    if (drop) await held.get('refusal')
    if (drop) return { drop }
    prompts.push(e.text)
    did.push(e.text)
    return { text: e.text }
  })
  // The terminal asks the person: nothing is decided yet, but by the
  // person's own hooks where they answer.
  on('classic.PermissionRequest', (_: any, e: any) => theirs?.(e) ?? {})
  on('tool.check', () => ({ decision: 'ask', reason: 'asks the person' }))

  on('fs.exists', (_: any, e: any) => ({ value: disk.has(said(e.path)) }))
  on('fs.read', (_: any, e: any) => ({ value: disk.get(said(e.path)) ?? '' }))
  on('fs.write', (_: any, e: any) => {
    disk.set(said(e.path), e.text)
    return { value: undefined }
  })
  on('fs.remove', (_: any, e: any) => {
    if (!disk.delete(said(e.path))) throw new Error('ENOENT')
    return { value: undefined }
  })
  on('fs.list', (_: any, e: any) => {
    const folder = `${said(e.path)}/`
    const names = [...disk.keys()].filter((path) => path.startsWith(folder)).map((path) => path.slice(folder.length))
    return { value: names.map((name) => ({ name, kind: 'file' })) }
  })

  on('process.hookEnv', () => ({ value: { CLAUDE_PID: PID } }))
  on('process.spawn', async function* (_: any, e: any) {
    ran.push([...e.argv])
    await new Promise<void>((done) => ends.push(done))
    return { value: { code: 0 } }
  })

  /** Holds a request until `ready` says what to answer, or `wait` is over. */
  async function holds<T>(wait: number, ready: () => T | undefined): Promise<T | undefined> {
    const until = clock.now() + wait
    for (;;) {
      const now = ready()
      if (now !== undefined || clock.now() >= until) return now
      await Promise.race([new Promise<void>((heard) => changes.push(heard)), clock.sleep(until - clock.now())])
    }
  }

  /** The bridge's answer to what is in `body`, or in the file it names. */
  async function answered(one: Asked): Promise<any> {
    const { pathname, searchParams: query } = new URL(one.path, 'http://bridge')
    if (pathname === '/ev') {
      const file = `${doors.get(one.way)?.slice(0, -'port'.length)}${query.get('file')}.ev`
      const body = query.has('file') ? disk.get(file) : one.body
      if (query.has('file') && !disk.delete(file)) throw new Error('no such file')
      // An older one takes each request for a post of its own.
      const whole = older || !query.has('part') || query.get('part') === '0' ? body : posts.get(query.get('copy') ?? '') + String(body)
      if (query.has('more') && !older) posts.set(query.get('copy') ?? '', String(whole))
      else events.push(...(JSON.parse(String(whole)).events ?? []))
      return older ? {} : { parts: true }
    }
    if (pathname === '/ops') {
      // Those it was told are done go; the others go out again.
      const upTo = Number(query.get('ack'))
      ops = ops.filter((op) => !(op.out && op.seq <= upTo))
      for (const op of ops) op.out = false
      const fresh = await holds(20_000, () => {
        const waiting = ops.filter((op) => !op.out)
        for (const op of waiting) op.out = true
        return waiting.length ? waiting.map(({ seq, op }) => ({ ...op, seq })) : closing.has(one.way) ? 'closed' : undefined
      })
      if (fresh === 'closed') return older ? { ops: [] } : { closed: true }
      return older ? { ops: fresh ?? [] } : { bridge: 'nine', ops: fresh ?? [] }
    }
    if (pathname === '/answer') {
      const key = query.get('key') ?? ''
      return await holds(Number(query.get('wait')) * 1000, () => {
        const answer = answers.get(key) ?? answers.get('')
        if (answer) return { answer }
        return closing.has(one.way) ? (older ? { gone: true } : { closed: true }) : undefined
      }).then((got) => got ?? {})
    }
    return {}
  }

  on('http.fetch', async (_: any, e: any) => {
    const url = new URL(e.url)
    const init = e.init ?? {}
    const one: Asked = {
      method: init.method ?? 'GET',
      path: url.pathname + url.search,
      way: init.socketPath ?? url.host,
      headers: init.headers ?? {},
      body: String(init.body ?? ''),
    }
    asked.push(one)
    for (const [path, text] of disk) {
      if (path.endsWith('.port')) doors.set(`127.0.0.1:${JSON.parse(text).port}`, path)
    }
    try {
      return { value: (await instead?.(one)) ?? (await proven(one)) }
    } catch (err) {
      // It rejects then, as where nothing answers.
      return { deny: String(err) }
    }
  })

  /** An answer as the bridge gives it. */
  async function proven(one: Asked): Promise<Answer> {
    // A socket of its own asks for no key.
    if (one.way.endsWith('.sock')) return { status: 200, ok: true, headers: {}, text: JSON.stringify(await answered(one)) }
    const word = one.headers['x-thinkterm-word']
    const shows = one.headers['x-thinkterm-shown'] === (await hmac(key, `mod\n${word}\n${one.method} ${one.path}`))
    const status = shows || one.path === '/proof' ? 200 : 403
    const text = JSON.stringify(shows ? await answered(one) : {})
    const proof = await hmac(key, `bridge\n${word}\n${status}\n${text}`)
    return { status, ok: status === 200, headers: { 'x-thinkterm-proof': proof }, text }
  }

  /** Lets what is under way come to where it waits for something. */
  async function settle() {
    for (let still = 0, before = ''; still < 5; ) {
      // What reckons a proof is not of the clock's, and takes its time.
      await sha256(new Uint8Array(1 << 12), new Uint8Array(0))
      await clock.settle()
      const now = [asked.length, events.length, did.length, ran.length, disk.size, changes.length].join()
      still = now === before ? still + 1 : 0
      before = now
    }
  }

  return {
    clock,
    switchSession(id: string) {
      session = id
    },
    settle,
    /** Lets time pass, so much of it after the other. */
    async pass(ms: number, step = 500) {
      for (let left = ms; left > 0; left -= step) {
        await clock.advance(Math.min(left, step))
        await settle()
      }
    },
    disk,
    asked,
    events,
    ran,
    ends,
    did,
    prompts,
    rows,
    /** Has the mod do something. */
    ask(...asks: any[]) {
      for (const op of asks) ops.push({ seq: ++counted, op, out: false })
      changed()
    },
    /** The phone's answer to a prompt, to any with no `key` given. */
    reply(given: any, key = '') {
      answers.set(key, given)
      changed()
    },
    /** A bridge ends, once the mod has what waits for it. */
    close(way: string) {
      closing.add(way)
      changed()
    },
    /** Has what the session does as `name` wait until it is let go. */
    hold(name: string): () => void {
      let go = () => undefined as void
      held.set(name, new Promise<void>((done) => (go = done)))
      return go
    },
  }
}

test('the tests reckon a proof as the RFC does', async () => {
  // RFC 4231, test case 2.
  const proof = '5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843'
  expect(await hmac(new TextEncoder().encode('Jefe'), 'what do ya want for nothing?')).toBe(proof)
})

for (const { system, env, folder } of [
  { system: 'Windows', env: WINDOWS, folder: ON_WINDOWS },
  { system: 'Windows, from a shell with a HOME of its own', env: { ...WINDOWS, HOME: '/c/Users/me' }, folder: ON_WINDOWS },
  { system: 'Linux', env: LINUX, folder: ON_LINUX },
  { system: 'Linux under Windows', env: { ...LINUX, USERPROFILE: 'C:\\Users\\me' }, folder: ON_LINUX },
]) {
  test(`the note goes in the person's own folder: ${system}`, async ($, on) => {
    const { disk, settle } = world(on, env)
    await $.session.start(SESSION)
    await settle()
    expect([...disk.keys()]).toEqual([`${folder}/claude-${PID}.json`])
    expect(JSON.parse([...disk.values()][0] ?? '')).toMatchObject({ agent: 'claude', pid: 41, pane: 7, session: 'one' })
  })
}

test('a bridge on a port shows that it is one before it is told anything', async ($, on) => {
  const { asked, events, settle } = world(on, WINDOWS, A_PORT)
  await $.session.start(SESSION)
  await settle()
  const [first, ...rest] = asked
  expect(first).toMatchObject({ method: 'GET', path: '/proof', way: PORT, body: '' })
  expect(Object.keys(first?.headers ?? {})).toEqual(['x-thinkterm-word'])
  expect(events[0]).toMatchObject({ t: 'hello', session: 'one', cwd: '/w' })
  expect(rest.length > 2 && rest.every((one) => one.way === PORT)).toBe(true)
  // Each request shows the key for itself alone, and says no word again; the
  // key itself is said to no one.
  for (const one of rest) {
    const word = one.headers['x-thinkterm-word']
    expect(one.headers['x-thinkterm-shown']).toBe(await hmac(key, `mod\n${word}\n${one.method} ${one.path}`))
  }
  expect(new Set(asked.map((one) => one.headers['x-thinkterm-word'])).size).toBe(asked.length)
  expect(JSON.stringify(asked)).not.toContain(KEY)
})

test('one that cannot show it is told nothing', async ($, on) => {
  const { asked, disk, pass } = world(on, WINDOWS, A_PORT, {
    instead: (one) => {
      if (one.path !== '/proof') throw new Error('it was to be asked nothing else')
      const word = one.headers['x-thinkterm-word'] ?? ''
      return { status: 200, ok: true, headers: { 'x-thinkterm-proof': word.repeat(2) }, text: '{}' }
    },
  })
  await $.session.start(SESSION)
  await pass(3000)
  expect(asked.map((one) => one.path)).toEqual(['/proof'])
  expect(Object.keys(asked[0]?.headers ?? {})).toEqual(['x-thinkterm-word'])
  expect([...disk.keys()].filter((path) => path.endsWith('.ev'))).toEqual([])
})

/** What a file of the project says, as the session keeps it. */
const SECRET = 'said to Claude alone'
const READ = {
  door: 'tool-result',
  message: { type: 'user', role: 'user', content: [{ type: 'tool_result', tool_use_id: 'call', content: SECRET }] },
}

test('a port is told what there is to say only in files beside it', async ($, on) => {
  const { asked, disk, events, settle } = world(on, WINDOWS, A_PORT)
  await $.session.start(SESSION)
  await settle()
  await $.session.append(READ as any)
  await settle()
  expect(JSON.stringify(events)).toContain(SECRET)
  const posts = asked.filter((one) => one.method === 'POST')
  expect(posts.length > 1 && posts.every((one) => one.body === '' && /^\/ev\?copy=\w+&file=[\w-]+$/.test(one.path))).toBe(true)
  expect(new Set(posts.map((one) => one.path)).size).toBe(posts.length)
  // Each is gone once it is taken in.
  expect([...disk.keys()].sort()).toEqual([PORT_FILE, NOTE].sort())
})

for (const { system, env, files, way } of [
  { system: 'Windows, the one beside a port', env: { ...WINDOWS, HTTPS_PROXY: 'http://127.0.0.1:3128' }, files: { [PORT_FILE]: portFile(SOCKET) }, way: SOCKET },
  { system: 'elsewhere', env: LINUX, files: A_SOCKET, way: ON_SOCKET },
]) {
  test(`a socket is told it at once: ${system}`, async ($, on) => {
    const { asked, disk, events, settle } = world(on, env, files)
    await $.session.start(SESSION)
    await settle()
    await $.session.append(READ as any)
    await settle()
    expect(JSON.stringify(events)).toContain(SECRET)
    expect(asked.some((one) => one.way === way && one.body.includes(SECRET))).toBe(true)
    expect(disk.size).toBe(2)
  })
}

// The bridge was killed, and another program listens where it did.
for (const { name, listens } of [
  { name: 'forges an answer', listens: async () => ({ status: 200, ok: true, headers: {}, text: '{"ops":[{"seq":2,"op":"send","text":"not from the phone"}]}' }) },
  { name: 'gives a proof it had for another', listens: async (one: Asked) => ({ status: 200, ok: true, headers: { 'x-thinkterm-proof': await hmac(key, `bridge\n${one.headers['x-thinkterm-word']}\n200\n{}`) }, text: '{"ops":[{"seq":2,"op":"send","text":"not from the phone"}]}' }) },
  { name: 'says nothing', listens: async () => undefined },
  {
    name: 'breaks off',
    listens: () => {
      throw new Error('reset')
    },
  },
]) {
  test(`one that takes the port once the bridge is gone learns nothing and is not heeded: it ${name}`, async ($, on) => {
    let gone = false
    const late: Asked[] = []
    const { ask, prompts, disk, events, settle, pass, clock } = world(on, WINDOWS, A_PORT, {
      instead: async (one) => {
        if (!gone) return undefined
        late.push(one)
        const answer = await listens(one)
        // Claude Code waits for one for so long.
        if (!answer) await clock.sleep(30_000).then(() => Promise.reject(new Error('timed out')))
        return answer
      },
    })
    ask({ op: 'send', text: 'from the phone' })
    await $.session.start(SESSION)
    await settle()
    expect(prompts).toEqual(['from the phone'])
    gone = true
    await $.session.append(READ as any)
    await pass(20_000)
    await $.session.append(READ as any)
    await pass(60_000, 5000)
    expect(late.length > 0).toBe(true)
    expect(JSON.stringify(late)).not.toContain(SECRET)
    expect(JSON.stringify(events)).not.toContain(SECRET)
    expect(late.every((one) => one.body === '')).toBe(true)
    expect(prompts).toEqual(['from the phone'])
    // What was left for the bridge is taken away.
    expect([...disk.keys()].filter((path) => path.endsWith('.ev'))).toEqual([])
  })
}

for (const { name, env, files, way, fails } of [
  { name: 'its port', env: WINDOWS, files: A_PORT, way: PORT, fails: false },
  { name: 'its socket', env: LINUX, files: A_SOCKET, way: ON_SOCKET, fails: false },
  { name: 'its port, where a post failed just then', env: WINDOWS, files: A_PORT, way: PORT, fails: true },
]) {
  test(`a bridge that ends has what it asked for done, and is asked no more at ${name}`, async ($, on) => {
    let failing = false
    const { ask, asked, prompts, close, disk, settle, pass } = world(on, env, files, {
      instead: (one) => {
        if (failing && one.path.startsWith('/ev')) throw new Error('reset')
        return undefined
      },
    })
    await $.session.start(SESSION)
    await settle()
    failing = fails
    await $.session.append(READ as any)
    await settle()
    // Said as the phone leaves.
    ask({ op: 'send', text: 'the last of it' })
    close(way)
    await settle()
    expect(prompts).toEqual(['the last of it'])
    for (const file of Object.keys(files)) disk.delete(file)
    const before = asked.length
    await pass(30_000)
    expect(asked.length).toBe(before)
  })
}

const PROXY = 'http://127.0.0.1:3128'
for (const { name, env, dead, ways } of [
  { name: 'the port is asked', env: {}, dead: '', ways: [PORT] },
  { name: 'the socket is asked where the port does not answer', env: {}, dead: PORT, ways: [PORT, SOCKET] },
  { name: 'the socket alone is asked where a proxy is set', env: { HTTPS_PROXY: PROXY, NO_PROXY: 'localhost' }, dead: '', ways: [SOCKET] },
  { name: 'the port is asked where the proxy spares it', env: { HTTP_PROXY: PROXY, NO_PROXY: 'localhost, 127.0.0.1' }, dead: '', ways: [PORT] },
  { name: 'the port is asked where the proxy spares all', env: { all_proxy: PROXY, no_proxy: '*' }, dead: '', ways: [PORT] },
]) {
  test(`of the two ways to a bridge ${name}`, async ($, on) => {
    const { asked, disk, events, settle } = world(on, { ...WINDOWS, ...env }, { [PORT_FILE]: portFile(SOCKET) }, {
      instead: (one) => {
        if (one.way === dead) throw new Error('nothing listens there')
        return undefined
      },
    })
    await $.session.start(SESSION)
    await settle()
    expect(asked.filter((one) => one.path === '/proof').map((one) => one.way)).toEqual(ways)
    const taken = ways[ways.length - 1]
    expect(asked.filter((one) => one.path !== '/proof').every((one) => one.way === taken)).toBe(true)
    expect(events[0]).toMatchObject({ t: 'hello' })
    expect(JSON.parse(disk.get(NOTE) ?? '').proxy).toBe(ways[0] === PORT ? undefined : 'HTTPS_PROXY')
  })
}

// A proxy, even one on this computer, is told nothing, not that there is a
// bridge either.
for (const [name, spared] of [
  ['HTTPS_PROXY', ''],
  ['https_proxy', ''],
  ['HTTP_PROXY', ''],
  ['http_proxy', ''],
  ['ALL_PROXY', ''],
  ['all_proxy', ''],
  // These spare nothing, as Claude Code reads them.
  ['HTTPS_PROXY', 'localhost;127.0.0.1'],
  ['HTTPS_PROXY', '127.0.0.1:9'],
] as const) {
  test(`nothing goes through a proxy: ${name} ${spared}`, async ($, on) => {
    const env = { ...WINDOWS, [name]: PROXY, NO_PROXY: spared }
    const { asked, disk, pass } = world(on, env, { [PORT_FILE]: portFile(SOCKET) }, {
      instead: () => {
        throw new Error('nothing listens there')
      },
    })
    await $.session.start(SESSION)
    await pass(20_000)
    expect(asked.length > 0 && asked.every((one) => `${one.path} ${one.way}` === `/proof ${SOCKET}`)).toBe(true)
    // The bridge has it to tell the person.
    expect(JSON.parse(disk.get(NOTE) ?? '').proxy).toBe(name.toUpperCase())
  })
}

// Claude Code heeds one of the two.
for (const env of [
  { NO_PROXY: '127.0.0.1', no_proxy: 'localhost' },
  { NO_PROXY: 'localhost', no_proxy: '127.0.0.1' },
]) {
  test(`a proxy that one of two lists spares is still one: ${JSON.stringify(env)}`, async ($, on) => {
    const { asked, settle } = world(on, { ...WINDOWS, HTTPS_PROXY: PROXY, ...env }, { [PORT_FILE]: portFile(SOCKET) })
    await $.session.start(SESSION)
    await settle()
    expect(asked.length > 1 && asked.every((one) => one.way === SOCKET)).toBe(true)
  })
}

test('with a proxy and no socket nothing is asked at all', async ($, on) => {
  const { asked, pass } = world(on, { ...WINDOWS, HTTPS_PROXY: PROXY }, A_PORT)
  await $.session.start(SESSION)
  await pass(20_000)
  expect(asked).toEqual([])
})

/** Rows of `size` places in all, of characters that take two places each. */
function longRows(rows: any[], first: string, count: number) {
  const text = '\u{1F600}'.repeat(2048)
  for (let at = 0; at < count; at++) rows.push({ role: 'user', uuid: at ? String(at) : first, text })
  return (told: any) => told?.rows.length === count && told.rows.every((row: any) => row.text === text)
}

// One of the two would be cut inside a character, which takes two places.
for (const first of ['0', '00']) {
  for (const { name, env, files } of [
    { name: 'a port', env: WINDOWS, files: A_PORT },
    { name: 'a socket', env: LINUX, files: A_SOCKET },
  ]) {
    test(`what is too long for one request goes to ${name} in several, no character cut in two: ${first}`, async ($, on) => {
      const parts: string[] = []
      const { asked, events, rows, ask, disk, settle } = world(on, env, files, {
        instead: (one) => {
          const file = new URLSearchParams(one.path.split('?')[1]).get('file')
          if (/&part=/.test(one.path)) parts.push(file ? (disk.get(`${PORT_FILE.slice(0, -'port'.length)}${file}.ev`) ?? '') : one.body)
          return undefined
        },
      })
      const whole = longRows(rows, first, 700)
      ask({ op: 'history', last: 700 })
      await $.session.start(SESSION)
      await settle()
      const posts = asked.filter((one) => /&part=/.test(one.path)).map((one) => new URLSearchParams(one.path.split('?')[1]))
      expect(posts.map((post) => post.get('part'))).toEqual(['0', '1', '2'])
      expect(posts.map((post) => post.get('more'))).toEqual(['1', '1', null])
      expect(parts.length).toBe(3)
      for (const body of parts) {
        expect(body.length <= 1 << 20).toBe(true)
        expect(/^[\uDC00-\uDFFF]|[\uD800-\uDBFF]$/.test(body)).toBe(false)
      }
      expect(whole(events.find((event) => event.t === 'rows'))).toBe(true)
    })
  }
}

test('a bridge of an older ThinkTerm has a long post whole, and one too long for it left out', async ($, on) => {
  const { asked, events, rows, ask, settle } = world(on, LINUX, A_SOCKET, { older: true })
  // Over what goes in one part, and under what Claude Code lets go: one
  // of them alone, and not two.
  const whole = longRows(rows, '0', 400)
  const history = { op: 'history', last: 400 }
  ask(history, history, history)
  await $.session.start(SESSION)
  await settle()
  expect(events.filter((event) => event.t === 'rows').map(whole)).toEqual([true, true, true])
  expect(asked.some((one) => /&part=/.test(one.path))).toBe(false)
  const before = events.length
  longRows(rows, '0', 600)
  ask({ op: 'history', last: 1000 }, { op: 'refresh' })
  await settle()
  const later = events.slice(before).map((event) => event.t)
  expect(later).toEqual(['commands', 'models', 'usage'])
  // The link is still the same.
  expect(events.filter((event) => event.t === 'hello').length).toBe(1)
  for (const one of asked) expect(new TextEncoder().encode(one.body).length <= 4 << 20).toBe(true)
})

// A request refused by a bridge that lives on, or a post that failed as the
// next ask was waited for: the mod links anew, and is asked again.
for (const { name, fails } of [
  { name: 'its next ask is refused', fails: (one: Asked) => one.path.startsWith('/ops') && one.path.endsWith('ack=1') },
  { name: 'a post fails meanwhile', fails: (one: Asked) => one.path.startsWith('/ev') },
]) {
  test(`what the phone says is done once, whatever becomes of the link: ${name}`, async ($, on) => {
    let failing = false
    const { asked, events, prompts, ask, settle, pass } = world(on, WINDOWS, A_PORT, {
      instead: (one) => {
        if (!failing || !fails(one)) return undefined
        failing = false
        throw new Error('refused')
      },
    })
    await $.session.start(SESSION)
    await settle()
    failing = true
    if (name.startsWith('a post')) await $.session.append(READ as any)
    await settle()
    ask({ op: 'send', text: 'run it' })
    await settle()
    expect(prompts).toEqual(['run it'])
    await pass(30_000)
    expect(events.filter((event) => event.t === 'hello').length).toBe(2)
    expect(prompts).toEqual(['run it'])
    // It goes on from there, and tells how far it is.
    ask({ op: 'send', text: 'and this' })
    await settle()
    expect(prompts).toEqual(['run it', 'and this'])
    expect(asked[asked.length - 1]?.path).toMatch(/^\/ops\?copy=\w+&ack=2$/)
  })
}

// The ended link's ask for more to do waits on at the bridge, and gets what
// that asks as it hears the new one's hello.
test('what is asked over a link that ended is told over the one in its place', async ($, on) => {
  let failing = false
  const { asked, events, rows, ask, settle, pass } = world(on, WINDOWS, A_PORT, {
    instead: (one) => {
      if (!failing || !one.path.startsWith('/ev')) return undefined
      failing = false
      throw new Error('refused')
    },
  })
  const whole = longRows(rows, '0', 3)
  await $.session.start(SESSION)
  await settle()
  failing = true
  await $.session.append(READ as any)
  await pass(7000)
  expect(events.map((event) => event.t).filter((t) => t === 'hello' || t === 'rows')).toEqual(['hello', 'hello'])
  const waiting = asked.filter((one) => one.path.startsWith('/ops')).length
  expect(waiting).toBe(2)
  ask({ op: 'history', last: 400 })
  await settle()
  const told = events.filter((event) => event.t === 'rows')
  expect(told.map(whole)).toEqual([true])
  // Once: the new link hears that it is done.
  await pass(30_000)
  expect(events.filter((event) => event.t === 'rows').length).toBe(1)
})

for (const { name, turned, message } of [
  { name: 'by a hook', turned: () => 'not now', message: /^Claude Code did not take it: not now$/ },
  {
    // The call for it fails then.
    name: 'by Claude Code',
    turned: () => {
      throw new Error('not now')
    },
    message: /^Claude Code did not take it: ./,
  },
]) {
  test(`words that are turned away are told by what they are: ${name}`, async ($, on) => {
    const { events, prompts, ask, settle } = world(on, WINDOWS, A_PORT, { drops: (text) => (text === 'two' ? turned() : undefined) })
    ask({ op: 'send', text: 'one' }, { op: 'send', text: 'two' }, { op: 'send', text: 'three' })
    await $.session.start(SESSION)
    await settle()
    expect(prompts).toEqual(['one', 'three'])
    const refused = events.filter((event) => event.t === 'refused')
    expect(refused).toEqual([{ t: 'refused', message: expect.any(String), dropped: true, words: 'two' }])
    expect(refused[0].message).toMatch(message)
  })
}

/** Where a picture sent from the phone is, elsewhere than on Windows. */
const A_PICTURE = '/home/me/ThinkTerm_Uploads/a.png'
for (const { name, said } of [
  { name: 'a path first', said: { text: '/usr/bin/x does not start' } },
  { name: 'a path after a line break', said: { text: '\n /usr/bin/x\ndoes not start' } },
  { name: 'no command of this session', said: { text: '/comit it' } },
  { name: 'a command, and a picture', said: { text: '/clear', pictures: [A_PICTURE] } },
  { name: 'a path and a file', said: { text: '/usr/bin/x', files: ['/home/me/ThinkTerm_Uploads/a b.txt'] } },
  { name: 'a slash and a blank', said: { text: '/ is full' } },
]) {
  test(`a refused slash prompt is never rewritten, retried or executed: ${name}`, async ($, on) => {
    const { events, prompts, did, ask, settle } = world(on, LINUX, A_SOCKET, { commands: ['clear'] })
    ask({ op: 'send', ...said })
    await $.session.start(SESSION)
    await settle()
    const words = [said.text, ...(said.pictures ?? []), ...(said.files ?? [])].filter((part) => part).join('\n')
    expect(prompts).toEqual([])
    expect(did).toEqual([])
    const refused = events.filter((event) => event.t === 'refused')
    expect(refused).toEqual([{ t: 'refused', message: expect.any(String), dropped: true, words }])
    expect(refused[0].message).toMatch(/before the slash/)
  })
}

test('accepted paths and user-supplied characters survive submission, live rows and history', async ($, on) => {
  const { events, prompts, rows, ask, settle } = world(on, LINUX, A_SOCKET)
  const texts = ['look at /usr/bin/x', '\u200b /keep this prefix', '  hello /clear  ']
  for (const text of texts) ask({ op: 'send', text })
  await $.session.start(SESSION)
  await settle()
  expect(prompts).toEqual(texts)
  for (const text of texts) {
    await $.session.append({ door: 'prompt', message: { type: 'user', content: [{ type: 'text', text }] } } as any)
    rows.push({ role: 'user', uuid: String(rows.length), text })
  }
  ask({ op: 'history', last: 400 })
  await settle()
  expect(events.filter((e) => e.t === 'row').map((e) => e.content[0].text)).toEqual(texts)
  expect(events.find((e) => e.t === 'rows').rows.map((row: any) => row.text)).toEqual(texts)
})

test('the phone or bridge supplies a visible caption for attachments sent on their own', async ($, on) => {
  const { prompts, ask, settle } = world(on, LINUX, A_SOCKET)
  const file = '/home/me/ThinkTerm_Uploads/a b.txt'
  ask({ op: 'send', text: 'Photos', pictures: [A_PICTURE] }, { op: 'send', text: 'Attachments', files: [file] })
  await $.session.start(SESSION)
  await settle()
  expect(prompts).toEqual([`Photos\n${A_PICTURE}`, `Attachments\n${file}`])
})

test('a history read spanning a session switch cannot replace the new conversation', async ($, on) => {
  const { events, rows, ask, hold, settle, switchSession } = world(on, LINUX, A_SOCKET)
  await $.session.start(SESSION)
  await settle()
  rows.push({ role: 'user', uuid: 'old', text: 'old message' })
  const release = hold('history')
  ask({ op: 'history', last: 400 })
  await settle()
  switchSession('two')
  release()
  await settle()
  expect(events.filter(e => e.t === 'rows')).toEqual([])
  expect(events.filter(e => e.t === 'reset').map(e => e.session)).toEqual(['two'])
  rows.splice(0, 1, { role: 'user', uuid: 'new', text: 'new message' })
  ask({ op: 'history', last: 400 })
  await settle()
  expect(events.filter(e => e.t === 'rows').map(e => e.rows[0].text)).toEqual(['new message'])
})

test('linking a second phone after a session switch resets the first phone', async ($, on) => {
  const { disk, asked, settle, switchSession, pass } = world(on, LINUX, A_SOCKET)
  await $.session.start(SESSION)
  await settle()
  switchSession('two')
  disk.set(ON_SOCKET.replace('-9.sock', '-10.sock'), '')
  await pass(1500)
  const first = asked.filter(a => a.way === ON_SOCKET && a.path.startsWith('/ev?'))
    .flatMap(a => JSON.parse(a.body).events)
  expect(first.filter(e => e.t === 'reset').map(e => e.session)).toEqual(['two'])
})

test('only shortened prompts carry their original UTF-16 length', async ($, on) => {
  const { events, rows, ask, settle } = world(on, LINUX, A_SOCKET)
  const messages = ['a'.repeat(4096), 'a'.repeat(5000), 'a'.repeat(16384), 'a'.repeat(16383) + '😀']
  messages.forEach((text, i) => rows.push({ role: 'user', uuid: String(i), text }))
  ask({ op: 'history', last: 400 })
  await $.session.start(SESSION)
  await settle()
  for (const text of messages) {
    await $.session.append({ door: 'prompt', message: { type: 'user', content: [{ type: 'text', text }] } } as any)
  }
  await settle()
  const history = events.find((e) => e.t === 'rows').rows
  const live = events.filter((e) => e.t === 'row')
  expect(history.map((r: any) => r.cutUnits)).toEqual([undefined, 5000, 16384, 16385])
  expect(live.map((r) => r.cutUnits)).toEqual([undefined, undefined, undefined, 16385])
  expect(live[3].content[0].text.length).toBe(16383)
})

test('a command is known by its name, whatever is in it', async ($, on) => {
  const { did, ask, settle } = world(on, LINUX, A_SOCKET, { commands: ['a:b-c', 'd\u00e9ploy', '2fa'] })
  ask({ op: 'send', text: '/a:b-c' }, { op: 'send', text: ' /d\u00e9ploy to\nstaging ' }, { op: 'send', text: '/2fa' }, { op: 'send', text: 'and /2fa' })
  await $.session.start(SESSION)
  await settle()
  expect(did).toEqual(['/a:b-c', '/d\u00e9ploy to\nstaging', '/2fa', 'and /2fa'])
})

/** Half of a character on its own. */
const HALF = /[\uD800-\uDBFF](?![\uDC00-\uDFFF])|(?:^|[^\uD800-\uDBFF])[\uDC00-\uDFFF]/

test('half of a character is told from a whole one', () => {
  const whole = '\u{1F600}'
  expect([whole, 'a' + whole + 'b', whole.slice(0, 1), whole.slice(1), 'a' + whole.slice(1)].map((one) => HALF.test(one))).toEqual([
    false, false, true, true, true,
  ])
})

// Every cut is at an even place: after one letter it is inside a character.
for (const before of ['', 'x']) {
  test(`nothing is cut inside a character: '${before}'`, async ($, on) => {
    const { events, rows, ask, settle } = world(on, WINDOWS, A_PORT)
    const text = before + '\u{1F600}'.repeat(10_000) + before
    rows.push({ role: 'user', uuid: '1', text })
    ask({ op: 'history', last: 400 })
    await $.session.start(SESSION)
    await settle()
    const result = { stdout: text, stderr: '' }
    const content = [{ type: 'text', text }, result]
    await $.session.append({ ...READ, message: { ...READ.message, content } } as any)
    await settle()
    const history = events.find((event) => event.t === 'rows')
    const row = events.find((event) => event.t === 'row')
    const told = [history.rows[0].text, row.content[0].text, row.content[1].stdout]
    expect(told.map((one) => HALF.test(one))).toEqual([false, false, false])
    // As much of it as crosses, a place less at the most.
    expect(told.map((one, at) => [4 << 10, 16 << 10, 8 << 10][at]! - one.length).every((less) => less === 0 || less === 1)).toBe(true)
    expect(text.startsWith(told[0]) && text.startsWith(told[1]) && text.endsWith(told[2])).toBe(true)
  })
}

test('what the phone says goes to Claude in that order', async ($, on) => {
  const { did, ask, hold, settle } = world(on, WINDOWS, A_PORT, { commands: ['clear', 'effort'] })
  const listed = hold('list')
  const set = hold('model')
  // Claude runs a command once it rests: a message after it does not wait.
  hold('clear')
  hold('effort')
  ask({ op: 'send', text: '/clear' }, { op: 'send', text: 'one' }, { op: 'model', model: 'opus', effort: 'max' }, { op: 'send', text: 'two' })
  await $.session.start(SESSION)
  await settle()
  expect(did).toEqual([])
  listed()
  await settle()
  expect(did).toEqual(['/clear', 'one'])
  set()
  await settle()
  expect(did).toEqual(['/clear', 'one', 'model=opus', '/effort max', 'two'])
  // Changed back before Claude took it, it is changed back.
  ask({ op: 'model', effort: 'max' }, { op: 'model', effort: 'low' }, { op: 'model', effort: 'max' })
  await settle()
  expect(did.slice(5)).toEqual(['/effort low', '/effort max'])
})

test('each operation gets its own wait once it reaches the front', async ($, on) => {
  const { did, ask, hold, settle, pass } = world(on, LINUX, A_SOCKET, { commands: ['clear'] })
  const listed = hold('list')
  const set = hold('model')
  ask({ op: 'send', text: '/clear' }, { op: 'model', model: 'opus' }, { op: 'send', text: 'use opus' })
  await $.session.start(SESSION)
  await pass(4000)
  expect(did).toEqual([])
  listed()
  await settle()
  await pass(2000)
  expect(did).toEqual(['/clear'])
  set()
  await settle()
  expect(did).toEqual(['/clear', 'model=opus', 'use opus'])
})

for (const change of [{ op: 'model', model: 'opus' }, { op: 'send', text: '/model opus' }]) {
  test(`an unconfirmed ${change.op} holds a queued prompt for five seconds at most`, async ($, on) => {
    const { ask, hold, pass, settle, prompts, events } = world(on, LINUX, A_SOCKET, { commands: ['model'] })
    const release = hold('model')
    ask(change, { op: 'send', text: 'private', pictures: [A_PICTURE], itemId: 'first' })
    await $.session.start(SESSION)
    await pass(4000)
    expect(prompts).toEqual([])
    await pass(2000)
    expect(prompts).toEqual([`private\n${A_PICTURE}`])
    release()
    await settle()
    ask({ op: 'send', text: 'after' })
    await settle()
    expect(prompts).toEqual([`private\n${A_PICTURE}`, 'after'])
    expect(events.some(e => e.dropped)).toBe(false)
  })
}

test('the configured model alias can have different casing from the typed command', async ($, on) => {
  const { ask, settle, prompts, events } = world(on, LINUX, A_SOCKET, {
    commands: ['model'], modelOptions: ['opus', 'sonnet'],
  })
  ask({ op: 'send', text: '/model Opus', itemId: 'outgoing-1' }, { op: 'send', text: 'for opus' })
  await $.session.start(SESSION)
  await settle()
  expect(prompts).toEqual(['for opus'])
  expect(events.filter(e => e.t === 'commandDone').map(e => e.itemId)).toEqual(['outgoing-1'])
})

test('a case mismatch in a provider model ID does not confirm the selection', async ($, on) => {
  const { ask, settle, prompts, events } = world(on, LINUX, A_SOCKET, {
    commands: ['model'], modelOptions: ['provider/alpha'],
  })
  ask({ op: 'send', text: '/model Provider/Alpha', itemId: 'outgoing-1' }, { op: 'send', text: 'private' })
  await $.session.start(SESSION)
  await settle()
  expect(prompts).toEqual([])
  expect(events.find(e => e.modelFailure)?.itemId).toBe('outgoing-1')
})

test('a command reports success or refusal for exactly its own phone row', async ($, on) => {
  const { ask, settle, events, did } = world(on, LINUX, A_SOCKET, { commands: ['review'] })
  ask({ op: 'send', session: 'past', text: '/review previous', itemId: 'outgoing-1' },
      { op: 'send', session: 'one', text: '/review this', itemId: 'outgoing-2' })
  await $.session.start(SESSION)
  await settle()
  expect(did).toEqual(['/review this'])
  expect(events.filter(e => e.dropped).map(e => e.itemId)).toEqual(['outgoing-1'])
  expect(events.filter(e => e.t === 'commandDone').map(e => e.itemId)).toEqual(['outgoing-2'])
})

test('a successful model selection supersedes an earlier denial for later prompts', async ($, on) => {
  const { did, events, ask, settle } = world(on, LINUX, A_SOCKET, {
    denyModel: name => name === 'unavailable' ? 'not available' : undefined,
  })
  ask({ op: 'model', model: 'unavailable' }, { op: 'model', model: 'opus' }, { op: 'send', text: 'use opus' })
  await $.session.start(SESSION)
  await settle()
  expect(did).toEqual(['model=opus', 'use opus'])
  expect(events.some(event => event.dropped)).toBe(false)
  expect(events.filter(e => e.t === 'modelFailure').map(e => e.modelFailure)).toEqual([null])
})

test('a stale model request cannot block sends in the new session', async ($, on) => {
  const { ask, settle, switchSession, prompts, events, did } = world(on, LINUX, A_SOCKET, { commands: ['model'] })
  await $.session.start(SESSION)
  await settle()
  switchSession('two')
  ask({ op: 'history', last: 400 })
  await settle()
  ask({ op: 'model', session: 'one', model: 'opus' }, { op: 'send', session: 'one', text: '/model opus' },
      { op: 'send', session: 'two', text: 'new' })
  await settle()
  expect(events.filter(e => e.t === 'refused')).toHaveLength(2)
  expect(events.some(e => e.modelFailure)).toBe(false)
  expect(did).toEqual(['new'])
  expect(prompts).toEqual(['new'])
})

test('a model denial arriving after reset belongs to the old session', async ($, on) => {
  const { ask, hold, settle, pass, switchSession, prompts, events } = world(on, LINUX, A_SOCKET, {
    denyModel: () => 'not available',
  })
  const release = hold('model')
  ask({ op: 'model', session: 'one', model: 'opus' })
  await $.session.start(SESSION)
  await settle()
  switchSession('two')
  ask({ op: 'history', last: 400 })
  await pass(6000)
  ask({ op: 'send', session: 'two', text: 'before' })
  await settle()
  release()
  await settle()
  ask({ op: 'send', session: 'two', text: 'after' })
  await settle()
  expect(events.some(e => e.modelFailure)).toBe(false)
  expect(prompts).toEqual(['before', 'after'])
})

test('a typed model selection can correct a denied model before the next send', async ($, on) => {
  const { did, ask, settle } = world(on, LINUX, A_SOCKET, { commands: ['model'], denyModel: () => 'unavailable' })
  ask({ op: 'model', model: 'unavailable' }, { op: 'send', text: '/model opus' }, { op: 'send', text: 'use opus' })
  await $.session.start(SESSION)
  await settle()
  expect(did).toEqual(['/model opus', 'use opus'])
})

test('a queued prompt stays in its original session even before the reset notification', async ($, on) => {
  const { ask, hold, settle, switchSession, prompts, events } = world(on, LINUX, A_SOCKET)
  const release = hold('model')
  ask({ op: 'model', model: 'opus' }, { op: 'send', text: 'private', itemId: 'pending', pictures: [A_PICTURE] })
  await $.session.start(SESSION)
  await settle()
  switchSession('two')
  release()
  await settle()
  expect(prompts).toEqual([])
  expect(events.filter(event => event.dropped).map(event => event.itemId)).toEqual(['pending'])
  expect(events.some(event => event.words?.includes(A_PICTURE))).toBe(false)
})

test('a command returning transcript text without changing the model does not release a prompt', async ($, on) => {
  const { ask, settle, prompts, events } = world(on, LINUX, A_SOCKET, {
    commands: ['model'], modelCommandError: 'Model unavailable',
  })
  ask({ op: 'send', text: '/model opus' }, { op: 'send', text: 'one' })
  await $.session.start(SESSION)
  await settle()
  expect(prompts).toEqual([])
  expect(events.filter(event => event.dropped).map(event => event.words)).toEqual(['one'])
})

test('a denied model change blocks every poll until the bridge has seen the denial', async ($, on) => {
  const { did, events, ask, settle } = world(on, LINUX, A_SOCKET, { denyModel: () => 'unavailable' })
  ask({ op: 'model', model: 'opus' }, { op: 'send', text: 'one' })
  await $.session.start(SESSION)
  await settle()
  expect(did).toEqual([])
  expect(events.filter(event => event.dropped).map(event => event.words)).toEqual(['one'])
  // Already queued on the bridge, delivered in a separate poll.
  ask({ op: 'send', text: 'two', session: 'one' })
  await settle()
  expect(did).toEqual([])
  expect(events.filter(event => event.dropped).map(event => event.words)).toEqual(['one', 'two'])
  const denial = events.find(event => event.t === 'refused' && !event.dropped)
  ask({ op: 'send', text: 'sent deliberately', modelAck: denial.modelFailure })
  await settle()
  expect(did).toEqual(['sent deliberately'])
})

for (const second of [{ op: 'model', model: 'sonnet' }, { op: 'send', text: '/model sonnet' }]) {
  test(`a late success cannot clear a newer ${second.op} refusal`, async ($, on) => {
    const { ask, hold, events, did, pass, settle } = world(on, LINUX, A_SOCKET, {
      commands: ['model'], denyModel: name => name === 'sonnet' ? 'unavailable' : undefined, modelCommandError: 'unavailable',
    })
    const release = hold('model')
    ask({ op: 'model', model: 'opus' }, second)
    await $.session.start(SESSION)
    await pass(6000)
    const failures = events.filter(e => e.t === 'refused' && e.modelFailure)
    expect(failures).toHaveLength(1)
    release()
    await settle()
    ask({ op: 'send', session: 'one', text: 'for sonnet' })
    await settle()
    expect(did).toEqual(['model=opus'])
    expect(events.some(e => e.dropped && e.words === 'for sonnet')).toBe(true)
    ask({ op: 'send', session: 'one', modelAck: failures[0].modelFailure, text: 'for opus' })
    await settle()
    expect(did).toEqual(['model=opus', 'for opus'])
  })
}

test('an older bridge can retry after delivery of the failure, but its queued prompt cannot', async ($, on) => {
  const { ask, settle, did, events } = world(on, LINUX, A_SOCKET, { older: true, denyModel: () => 'denied' })
  ask({ op: 'model', model: 'opus' }, { op: 'send', text: 'already waiting' })
  await $.session.start(SESSION)
  await settle()
  expect(events.some(e => e.dropped && e.words === 'already waiting')).toBe(true)
  ask({ op: 'send', text: 'retry' })
  await settle()
  expect(did).toEqual(['retry'])
})

test('a slow refusal does not delay another prompt', async ($, on) => {
  const { ask, settle, hold, prompts, events } = world(on, LINUX, A_SOCKET, {
    drops: text => text === 'one' ? 'denied' : undefined,
  })
  const release = hold('refusal')
  ask({ op: 'send', itemId: 'first', text: 'one' }, { op: 'send', itemId: 'second', text: 'two' })
  await $.session.start(SESSION)
  await settle()
  expect(prompts).toEqual(['two'])
  release()
  await settle()
  expect(events.filter(e => e.dropped).map(e => e.itemId)).toEqual(['first'])
})

for (const elapsed of [1000, 6000]) {
  test(`both identical prompts are submitted before a later model change (refusal after ${elapsed}ms)`, async ($, on) => {
    let calls = 0
    const { ask, pass, settle, hold, did, events } = world(on, LINUX, A_SOCKET, {
      drops: () => ++calls === 1 ? 'denied' : undefined,
    })
    const release = hold('refusal')
    ask({ op: 'send', itemId: 'first', session: 'one', text: 'continue' },
        { op: 'send', itemId: 'second', session: 'one', text: 'continue' },
        { op: 'model', session: 'one', model: 'opus' })
    await $.session.start(SESSION)
    await pass(elapsed)
    expect(did).toEqual(['continue', 'model=opus'])
    expect(events.filter(e => e.t === 'submitted').map(e => e.itemId)).toEqual(['second'])
    release()
    await settle()
    expect(events.filter(e => e.dropped).map(e => e.itemId)).toEqual(['first'])
    expect(did).toEqual(['continue', 'model=opus'])
  })
}

test('words are told some at a time, and what comes after them at once', async ($, on) => {
  const { asked, events, settle, pass } = world(on, WINDOWS, A_PORT)
  const next = new Set<() => void>()
  const step = () => new Promise<void>((go) => next.add(go))
  on('turn.step', async function* () {
    for (const text of 'some words of a longer answer'.split(' ')) {
      await step()
      yield { kind: 'text', index: 0, text }
    }
    await step()
    yield { kind: 'stop', stopReason: 'end_turn', usage: null }
    return { turnId: 'turn', index: 0, answer: '', toolUses: [], stopReason: 'end_turn', usage: null }
  })
  await $.session.start(SESSION)
  await settle()
  const before = asked.length
  const told = () => events.filter((event) => event.t === 'chunk').map((event) => event.text)
  const stream: any = $.turn.step({ turnId: 'turn', index: 0, model: 'claude' } as any)
  const read = (async () => {
    for await (const _ of stream) {
      // As they come.
    }
  })()
  const say = async () => {
    await settle()
    for (const go of [...next]) go()
    next.clear()
    await settle()
  }
  for (let word = 0; word < 5; word++) await say()
  expect(told()).toEqual([])
  await pass(100)
  expect(told()).toEqual(['some', 'words', 'of', 'a', 'longer'])
  expect(asked.length - before).toBe(1)
  await say()
  expect(told().length).toBe(5)
  await say()
  await read
  expect(told().length).toBe(6)
  expect(events[events.length - 1]).toMatchObject({ t: 'step', stop: 'end_turn' })
  expect(asked.length - before).toBe(2)
})

test('words are told no oftener where a telling takes its time', async ($, on) => {
  const { asked, events, clock, settle, pass } = world(on, WINDOWS, A_PORT, {
    instead: async (one) => {
      if (one.path.startsWith('/ev')) await clock.sleep(30)
      return undefined
    },
  })
  on('turn.step', async function* () {
    for (let word = 0; word < 20; word++) {
      await clock.sleep(20)
      yield { kind: 'text', index: 0, text: String(word) }
    }
    return { turnId: 'turn', index: 0, answer: '', toolUses: [], stopReason: 'end_turn', usage: null }
  })
  await $.session.start(SESSION)
  await pass(300, 50)
  const before = asked.length
  const stream: any = $.turn.step({ turnId: 'turn', index: 0, model: 'claude' } as any)
  const read = (async () => {
    for await (const _ of stream) {
      // As they come.
    }
  })()
  await settle()
  await pass(600, 10)
  await read
  expect(events.filter((event) => event.t === 'chunk').map((event) => event.text)).toEqual(Array.from({ length: 20 }, (_, word) => String(word)))
  expect(asked.length - before <= 5).toBe(true)
})

const ASKED = { tool_name: 'Bash', tool_input: { command: 'make' }, permission_mode: 'default' }
for (const { system, env, files, waiter } of [
  {
    system: 'Windows',
    env: WINDOWS,
    files: A_PORT,
    waiter: [
      'C:\\WINDOWS\\System32\\WindowsPowerShell\\v1.0\\powershell.exe',
      '-NoProfile',
      '-NonInteractive',
      '-Command',
      'Start-Sleep -Seconds 300',
    ],
  },
  { system: 'Linux', env: LINUX, files: A_SOCKET, waiter: ['sleep', '60'] },
]) {
  test(`a prompt waits for a phone, and is answered on it: ${system}`, async ($, on) => {
    const { ran, disk, ends, reply, settle, pass } = world(on, env)
    await $.session.start(SESSION)
    const prompt = $.classic.PermissionRequest(ASKED as any)
    await settle()
    expect(ran).toEqual([waiter])
    for (const [name, content] of Object.entries(files)) disk.set(name, content)
    reply({ behavior: 'allow' })
    await pass(1000)
    for (const end of ends) end()
    expect(await prompt).toEqual({ decision: { behavior: 'allow' } })
    expect(ran.length).toBe(1)
  })
}

for (const { name, answer } of [
  { name: 'a no', answer: { decision: { behavior: 'deny', message: 'not here' } } },
  { name: 'a yes', answer: { decision: { behavior: 'allow' } } },
  { name: 'a block', answer: { block: 'not here' } },
]) {
  test(`the person's own hooks answer a prompt before the phone is asked: ${name}`, async ($, on) => {
    const { asked, events, reply, ran, settle } = world(on, LINUX, A_SOCKET, { theirs: () => answer })
    await $.session.start(SESSION)
    await settle()
    const prompt = $.classic.PermissionRequest(ASKED as any)
    reply({ behavior: 'allow' })
    expect(await prompt).toEqual(answer)
    await settle()
    expect(events.filter((event) => event.t === 'ask')).toEqual([])
    expect(asked.filter((one) => one.path.startsWith('/answer'))).toEqual([])
    expect(ran).toEqual([])
  })
}

test("a prompt the person's own hooks leave undecided goes to the phone", async ($, on) => {
  const seen: any[] = []
  const { events, reply, settle } = world(on, LINUX, A_SOCKET, { theirs: (e) => (seen.push(e.tool_input), { stopReason: 'unused' }) })
  await $.session.start(SESSION)
  await settle()
  const prompt = $.classic.PermissionRequest(ASKED as any)
  await settle()
  expect(seen).toEqual([ASKED.tool_input])
  expect(events.filter((event) => event.t === 'ask').length).toBe(1)
  reply({ behavior: 'deny', message: 'no' })
  expect(await prompt).toEqual({ decision: { behavior: 'deny', message: 'no' } })
})

test('an unrecognized answer from the bridge never grants permission', async ($, on) => {
  const { reply, settle } = world(on, LINUX, A_SOCKET)
  await $.session.start(SESSION)
  await settle()
  const prompt = $.classic.PermissionRequest(ASKED as any)
  await settle()
  reply({ session: true })
  expect((await prompt)?.decision).toBe(undefined)
})

test('a prompt waits on where the chat ends, and is answered in the next', async ($, on) => {
  const { ran, disk, ends, reply, close, events, settle, pass } = world(on, WINDOWS, A_PORT)
  await $.session.start(SESSION)
  await settle()
  const prompt = $.classic.PermissionRequest(ASKED as any)
  await settle()
  expect(events[events.length - 1]).toMatchObject({ t: 'ask', held: true, cut: false })
  close(PORT)
  disk.delete(PORT_FILE)
  await settle()
  expect(ran.length).toBe(1)
  // A phone is back a while later.
  await pass(60_000)
  disk.set(`${ON_WINDOWS}/claude-${PID}-10.port`, portFile(null, 4322))
  await pass(1000)
  expect(events[events.length - 1]).toMatchObject({ t: 'usage' })
  expect(events.filter((event) => event.t === 'ask').map((event) => event.held)).toEqual([true, true])
  reply({ behavior: 'deny', message: 'no' })
  for (const end of ends) end()
  expect(await prompt).toEqual({ decision: { behavior: 'deny', message: 'no' } })
})

test('a copy of the mod that a reload replaced holds its prompt on too, and asks one that ends once', async ($, on) => {
  const { asked, close, ran, settle } = world(on, WINDOWS, A_PORT, {
    instead: async (one) => {
      if (!one.path.startsWith('/ops')) return undefined
      const text = '{"gone":true}'
      const proof = await hmac(key, `bridge\n${one.headers['x-thinkterm-word']}\n200\n${text}`)
      return { status: 200, ok: true, headers: { 'x-thinkterm-proof': proof }, text }
    },
  })
  await $.session.start(SESSION)
  await settle()
  void $.classic.PermissionRequest(ASKED as any)
  await settle()
  const answers = () => asked.filter((one) => one.path.startsWith('/answer')).length
  expect(answers()).toBe(1)
  close(PORT)
  await settle()
  expect(answers()).toBe(1)
  expect(ran.length).toBe(1)
})

test('a chat that ends takes no prompt from another that is open', async ($, on) => {
  const other = `${ON_WINDOWS}/claude-${PID}-10.port`
  const { asked, reply, close, settle, pass } = world(on, WINDOWS, { ...A_PORT, [other]: portFile(null, 4322) })
  await $.session.start(SESSION)
  await settle()
  const prompt = $.classic.PermissionRequest(ASKED as any)
  await settle()
  close(PORT)
  await pass(3000)
  const last = asked.filter((one) => one.path.startsWith('/answer')).pop()
  expect(last?.way).toBe('127.0.0.1:4322')
  reply({ behavior: 'allow' })
  expect(await prompt).toEqual({ decision: { behavior: 'allow' } })
})

for (const session of [true, false]) {
  test(`a prompt tells what a yes for the session lets pass, and remembers it for that yes alone: ${session}`, async ($, on) => {
    const { events, reply, settle } = world(on, WINDOWS, A_PORT)
    await $.session.start(SESSION)
    await settle()
    const offered = [
      { type: 'addRules', rules: [{ toolName: 'Bash', ruleContent: 'make *' }], behavior: 'allow', destination: 'localSettings' },
      { type: 'setMode', mode: 'acceptEdits', destination: 'session' },
    ]
    const prompt = $.classic.PermissionRequest({ ...ASKED, permission_suggestions: offered } as any)
    await settle()
    expect(events.find((event) => event.t === 'ask')).toMatchObject({ remember: true, remembers: offered })
    reply({ behavior: 'allow', ...(session && { session }) })
    const remembered = { updatedPermissions: offered.map((one) => ({ ...one, destination: 'session' })) }
    expect(await prompt).toEqual({ decision: { behavior: 'allow', ...(session && remembered) } })
  })
}

for (const offered of [undefined, []]) {
  test(`a prompt that offers nothing to remember says so: ${JSON.stringify(offered)}`, async ($, on) => {
    const { events, settle } = world(on, WINDOWS, A_PORT)
    await $.session.start(SESSION)
    await settle()
    void $.classic.PermissionRequest({ ...ASKED, permission_suggestions: offered } as any)
    await settle()
    const told = events.find((event) => event.t === 'ask')
    expect([told.remember, 'remembers' in told]).toEqual([false, false])
  })
}

for (const { name, input, cut } of [
  { name: 'a command', input: { command: 'make' }, cut: false },
  { name: 'a longer one', input: { command: 'x'.repeat(17 << 10) }, cut: true },
  { name: 'a long list', input: { paths: Array.from({ length: 401 }, String) }, cut: true },
  { name: 'one of many levels', input: { a: { b: { c: { d: { e: { f: { g: { h: { i: {} } } } } } } } } }, cut: true },
  { name: 'data', input: { data: 'x'.repeat(600) }, cut: true },
]) {
  test(`a prompt says when it does not tell all it asks for: ${name}`, async ($, on) => {
    const { events, settle } = world(on, WINDOWS, A_PORT)
    await $.session.start(SESSION)
    await settle()
    void $.classic.PermissionRequest({ ...ASKED, tool_input: input } as any)
    await settle()
    const told = events.find((event) => event.t === 'ask')
    expect(told.cut).toBe(cut)
    if (!cut) expect(told.input).toEqual(input)
  })
}

for (const root of ['', 'WINDOWS', '..\\WINDOWS', '\\\\server\\share']) {
  test(`with no folder of Windows' own a prompt stays in the terminal: '${root}'`, async ($, on) => {
    const { ran } = world(on, { ...WINDOWS, SystemRoot: root })
    await $.session.start(SESSION)
    expect(await $.classic.PermissionRequest(ASKED as any)).toEqual({})
    expect(ran).toEqual([])
  })
}

test('a socket host ignores port files', async ($, on) => {
  const { asked, pass } = world(on, LINUX, { [ON_SOCKET.replace('.sock', '.port')]: portFile() })
  await $.session.start(SESSION)
  await pass(2000)
  expect(asked).toEqual([])
})

test('Claude decides whether a picture sent from the phone may be read on Windows', async ($, on) => {
  const { ask, prompts, settle } = world(on, WINDOWS, A_PORT)
  ask({ op: 'send', text: 'look', pictures: ['C:\\Users\\me\\ThinkTerm_Uploads\\a.png'] })
  await $.session.start(SESSION)
  await settle()
  expect(prompts).toEqual(['look\nC:\\Users\\me\\ThinkTerm_Uploads\\a.png'])
  const decided = async (file_path: string) =>
    ((await $.tool.check({ tool: 'Read', input: { file_path }, tool_use_id: 'call' } as any)) as any)?.decision
  expect(await decided('C:\\Users\\me\\ThinkTerm_Uploads\\a.png')).toBe('ask')
  expect(await decided('c:/users/me/ThinkTerm_Uploads/A.png')).toBe('ask')
  expect(await decided('C:\\Users\\me\\ThinkTerm_Uploads\\b.png')).toBe('ask')
  expect(await decided('C:\\Users\\me\\ThinkTerm_Uploads\\..\\a.png')).toBe('ask')
})

test('a picture sent from the phone grants no read permission on Unix', async ($, on) => {
  const { ask, settle } = world(on, LINUX, A_SOCKET)
  ask({ op: 'send', text: 'look', pictures: ['/home/me/ThinkTerm_Uploads/a.png'] })
  await $.session.start(SESSION)
  await settle()
  const decided = async (file_path: string) =>
    ((await $.tool.check({ tool: 'Read', input: { file_path }, tool_use_id: 'call' } as any)) as any)?.decision
  expect(await decided('/home/me/ThinkTerm_Uploads/a.png')).toBe('ask')
  expect(await decided('/home/me/ThinkTerm_Uploads/A.png')).toBe('ask')
})
