// ThinkTerm chat mod: lets ThinkTerm's app follow this Claude Code session
// and talk to it from a phone. ThinkTerm puts it here and keeps it current.
//
// It only relays. While no chat is open it looks, once a second, for a
// ThinkTerm bridge listening for this process (a Unix socket in ThinkTerm's
// chat folder, or, on Windows, a file there that names a port of this
// computer's); when one is there it tells the bridge what happens in the
// session and does what the bridge asks: send what was said, stop the turn,
// change the model, answer a permission prompt or a question. The bridge
// turns all of it into the chat.
import type { Register } from 'claude-code'

const MOD_VERSION = 17

/** ThinkTerm's chat folder, under the home folder. */
const CHAT_DIR = '/.local/state/thinkterm/agent-chat'
/** How often the folder is looked at for a bridge, in milliseconds. */
const LOOK_EVERY = 1000
/** How long a bridge that could not be reached is left alone. */
const RETRY_AFTER = 5000
/** What has one with a key show that it is the bridge, and how long it may
 * take to, each way there is to it. */
const WHO = '/proof'
const GREET_WAIT = 5000
/** The most text one string carries across. */
const TEXT_KEPT = 16 << 10
/** The most of a command's output carried across: its end. */
const OUTPUT_KEPT = 8 << 10
/** The most text one string of history carries: thousands of rows go at once. */
const HISTORY_KEPT = 4 << 10
/** How long one ask for the phone's answer waits, in seconds: short, so a
 * prompt answered in the terminal, or a turn stopped, lets go soon. */
const ANSWER_WAIT = 3
/** How long a prompt with no bridge to put it to waits at a time, in
 * seconds, before it looks whether Claude still waits on one: a bridge that
 * links, or an answer in the terminal, ends the wait at once. */
const LINK_WAIT = 60
/** The same on Windows, where a wait costs a larger program. */
const LINK_WAIT_WINDOWS = 300
/** A hold lets go with this much of its hook's own time left, in ms. */
const HOLD_SPARE = 2000
/** How long Claude's words are collected before they are told, in ms: they
 * come a few letters at a time, and each telling is a request. */
const WORDS_EVERY = 100
/** How long what goes to Claude after something else waits for it at most. */
const ORDER_WAIT = 5000
/** The most rows of history one ask reads. */
const ROWS_MOST = 4096
/** The rows the bridge is told of as they are kept. */
const DOORS = ['prompt', 'command', 'response', 'tool-result', 'notice', 'compaction']
/** This mod's name, as Claude Code knows it. */
const NAME = 'thinkterm-chat'
/** How much of the transcript's end is read at a time for the session's
 * name, and how far back it is looked for at most. Claude Code writes the
 * name again as the session goes on, so it is near the end. */
const TITLE_CHUNK = 256 << 10
const TITLE_LOOK_MOST = 4 << 20
/** How far each read reaches into the one after it: a name's line cut where
 * one read starts is whole in the next. */
const TITLE_OVERLAP = 4 << 10

/** A bridge's port, and the key its file gave: each side shows the other
 * that it has it with all it says, as others on this computer reach the port
 * too, and may listen there once the bridge is gone. */
type Door = {
  port: number
  /** The Unix socket beside the port, where that is the way to it. */
  socket?: string
  key: Uint8Array
}

/** Where a bridge is: a socket at `path`, or what the file there says. */
type Way = { path: string; door?: Door }

type Link = Way & {
  queue: unknown[]
  /** For older bridges that cannot tag a send with the last model refusal. */
  deliveredFailure?: string
  /** What is in the queue is to go now. */
  due: boolean
  sending: boolean
  /** It holds words of Claude's, which go in a moment. */
  collecting: boolean
  alive: boolean
  /** The bridge took something: it is there, not a socket left behind. */
  heard: boolean
  /** Whether it puts together a post that comes in parts: one of an older
   * ThinkTerm does not. Not known until it answered one. */
  parts?: boolean
}

type Me = {
  pid: string
  pane: string
  windows: boolean
  mux?: string
  dir: string
  note: string
  /** The command that only waits. */
  wait?: string[]
  /** On Windows, what keeps this mod from a bridge's port. */
  proxy?: string
}

type Ask = {
  t: 'ask'
  key: string
  tool: string
  input: unknown
  mode?: string
  /** Not all of what is asked for is in `input`: it is too long. */
  cut: boolean
  /** The prompt offers to remember the yes (rules, or a mode, for the session). */
  remember: boolean
  /** What that lets pass from then on, as Claude tells it: the phone shows it. */
  remembers?: unknown
  held: boolean
}

/** This process, as the bridge finds it: set once the session starts. */
let me: Me | undefined
/** This copy of the module: a reload is another, which the bridge tells apart. */
const copy = `${Date.now().toString(36)}${Math.random().toString(36).slice(2, 8)}`
const links = new Map<string, Link>()
/** Bridges on a port, being asked to show that they are. */
const greeted = new Set<string>()
/** Bridges that could not be reached, which are left alone for a while. */
const failed = new Set<string>()
/** How far each bridge's asks are done, by its path. It counts them on where
 * this mod links to it anew, and tells again those it did not hear are done. */
const done = new Map<string, { bridge: string; seq: number }>()
/** What was said on the phone goes to Claude in that order: settled once the
 * last of it is on its way. */
let lastSaid: Promise<unknown> = Promise.resolve()
// A selection may finish after its session has ended.
let selection: { changing: boolean; failure?: string } = { changing: false }
let failures = 0
/** How many files were left for bridges on a port. */
let left = 0
let watching = false
let looking = false
/** The main loop's running turn. */
let turnId: string | undefined
/** Told as working with no turn of ours seen: this mod came in while
 * Claude was busy (a reload mid-turn). Told as done once it is idle. */
let busyUnseen = false
/** How often Claude is asked whether it is still busy, then, in ms. */
const BUSY_LOOK_EVERY = 2000
let sessionId = ''
/** The session's own name (`/rename`), as last told: null for none,
 * undefined before it was told. */
let title: string | null | undefined = undefined
let mode: string | undefined
let effort: string | undefined
/** The one asked for on the phone, until Claude has taken it. */
let effortNext: string | undefined
/** The tool calls being decided, newest last: what a permission prompt is about. */
const checks: { id: string; tool: string; input: unknown; agent?: string; claimed: boolean }[] = []
/** The permission prompts and questions waiting, by key. */
const asks = new Map<string, Ask>()
/** Asks answered or dropped, which a hook still holding one lets go of. */
const settled = new Set<string>()
/** The holds waiting for a bridge, by key: each ends its own wait. */
const wakers = new Map<string, () => void>()
/** The commands the session takes, by name, as last listed. */
let commandNames = new Set<string>()

/**
 * The most pictures told of one call's result, and the largest (base64):
 * a result's row stays well inside what one request to a bridge carries.
 */
const PICTURES_TOLD = 3
const PICTURE_TOLD_LARGEST = 8 << 20
/** The most pictures told with history, the newest calls', and the most
 *  bytes of them (base64): the history's request stays well inside what a
 *  bridge takes, its rows besides. */
const HISTORY_PICTURES = 6
const HISTORY_PICTURES_MOST = 12 << 20
/** About the most one post to a bridge carries: what is past it waits for
 *  the next (the bridge takes at most 48 MiB). */
const REQUEST_MOST = 16 << 20
/** The most characters of it in one request: Claude Code refuses one of
 *  over 4 MiB, and each may take three bytes. */
const PIECE_MOST = 1 << 20
/** The most bytes of it, for a bridge that does not put parts together. */
const WHOLE_MOST = 4 << 20

/**
 * The pictures calls gave back in a result row (a picture read, a
 * screenshot taken), by call: what `slim` leaves out of the row.
 */
function picturesOf(content: unknown): { id: string; images: unknown[] }[] {
  if (!Array.isArray(content)) return []
  const out: { id: string; images: unknown[] }[] = []
  for (const block of content as any[]) {
    if (block?.type !== 'tool_result' || typeof block.tool_use_id !== 'string' || !Array.isArray(block.content)) continue
    const images = block.content
      .filter(
        (part: any) =>
          part?.type === 'image' &&
          part.source?.type === 'base64' &&
          typeof part.source.data === 'string' &&
          part.source.data.length <= PICTURE_TOLD_LARGEST,
      )
      .slice(0, PICTURES_TOLD)
    if (images.length) out.push({ id: block.tool_use_id, images })
  }
  return out
}

/** The pictures in a call's result as history keeps it, in whatever shape. */
function imagesIn(value: unknown, depth: number, found: unknown[], most: number) {
  if (found.length >= most || depth > 6 || value === null || typeof value !== 'object') return
  if (Array.isArray(value)) {
    for (const part of value) imagesIn(part, depth + 1, found, most)
    return
  }
  const part: any = value
  if (part.type === 'image') {
    const data = part.source?.type === 'base64' ? part.source.data : part.data
    if (typeof data === 'string' && data.length <= PICTURE_TOLD_LARGEST) found.push(part)
    return
  }
  for (const inner of Object.values(part)) imagesIn(inner, depth + 1, found, most)
}

/** The first `most` of `text`, and not half of a character at the cut. */
function firstOf(text: string, most: number): string {
  if (text.length <= most) return text
  return text.slice(0, (text.charCodeAt(most - 1) & 0xfc00) === 0xd800 ? most - 1 : most)
}

/** The last `most` of `text`, and not half of a character at the cut. */
function lastOf(text: string, most: number): string {
  const at = text.length - most
  if (at <= 0) return text
  return text.slice((text.charCodeAt(at) & 0xfc00) === 0xdc00 ? at + 1 : at)
}

/** A value cut to what crosses: long strings shortened, pictures left out.
 * `cut` is called where something of it is not told. */
function slim(value: unknown, depth: number, kept: number = TEXT_KEPT, cut: () => void = () => undefined): unknown {
  if (typeof value === 'string') {
    if (value.length > kept) cut()
    return firstOf(value, kept)
  }
  if (value === null || typeof value !== 'object') return value
  if (depth > 8) return void cut()
  if (Array.isArray(value)) {
    if (value.length > 400) cut()
    return value.slice(0, 400).map((x) => slim(x, depth + 1, kept, cut))
  }
  const out: Record<string, unknown> = {}
  for (const [key, x] of Object.entries(value as Record<string, unknown>)) {
    const picture = key === 'data' && typeof x === 'string' && x.length > 512
    if (picture || key === 'base64' || key === 'originalFile' || key === 'originalFileContents') {
      cut()
      continue
    }
    if ((key === 'stdout' || key === 'stderr') && typeof x === 'string') {
      const most = Math.min(OUTPUT_KEPT, kept)
      if (x.length > most) cut()
      out[key] = lastOf(x, most)
      continue
    }
    out[key] = slim(x, depth + 1, kept, cut)
  }
  return out
}

function shortText(text: unknown): string | undefined {
  if (typeof text !== 'string') return undefined
  return lastOf(text, OUTPUT_KEPT)
}

/** Tells every bridge. */
function push($: any, ev: any) {
  for (const link of links.values()) tell($, link, ev)
}

/** Tells one bridge: at once, but for words as Claude writes them. What was
 * asked over a link that ended since is told over the one in its place: that
 * one's first asks, too, may still come over the one that ended. */
function tell($: any, asked: Link, ev: any) {
  const link = asked.alive ? asked : links.get(asked.path)
  if (!link) return
  link.queue.push(ev)
  if (ev.t !== 'chunk') return void flush($, link)
  if (link.collecting) return
  link.collecting = true
  $.clock.after(WORDS_EVERY, () => {
    link.collecting = false
    void flush($, link)
  })
}

function hexOf(bytes: Uint8Array): string {
  return Array.from(bytes, (byte) => byte.toString(16).padStart(2, '0')).join('')
}

/** HMAC-SHA256 of `what` under a key of 32 bytes, in hex. */
async function signed(key: Uint8Array, what: string): Promise<string> {
  const digest = async (pad: number, rest: Uint8Array) => {
    const whole = new Uint8Array(64 + rest.length).fill(pad, 0, 64)
    key.forEach((byte, at) => (whole[at] = byte ^ pad))
    whole.set(rest, 64)
    return new Uint8Array(await crypto.subtle.digest('SHA-256', whole))
  }
  return hexOf(await digest(0x5c, await digest(0x36, new TextEncoder().encode(what))))
}

/** Asks a bridge, posting `body` where there is one. With a key each side
 * shows that it has it: this one over what it asks, and only an answer that
 * the bridge's shows is one. */
async function request($: any, way: Way, path: string, body?: string, timeoutMs?: number): Promise<any> {
  const init: any = body === undefined ? {} : { method: 'POST', headers: { 'content-type': 'application/json' }, body }
  if (timeoutMs) init.timeoutMs = timeoutMs
  const door = way.door
  if (!door) return await $.http.fetch(`http://bridge${path}`, { ...init, socketPath: way.path })
  const word = hexOf(crypto.getRandomValues(new Uint8Array(16)))
  init.headers = { ...init.headers, 'x-thinkterm-word': word }
  // Anyone may ask who it is.
  if (path !== WHO) {
    const asks = `${body === undefined ? 'GET' : 'POST'} ${path}`
    init.headers['x-thinkterm-shown'] = await signed(door.key, `mod\n${word}\n${asks}`)
  }
  const answer = door.socket
    ? await $.http.fetch(`http://bridge${path}`, { ...init, socketPath: door.socket })
    : await $.http.fetch(`http://127.0.0.1:${door.port}${path}`, { ...init, redirect: 'manual' })
  const proof = await signed(door.key, `bridge\n${word}\n${answer.status}\n${answer.text}`)
  if (answer.headers?.['x-thinkterm-proof'] !== proof) throw new Error('not the bridge')
  return answer
}

/** The way to the bridge that left the file at `path`, once what answers
 * there has shown that it is that bridge. */
async function greet($: any, path: string): Promise<Door> {
  const said = JSON.parse(await $.fs.read(path))
  const port = Number(said?.port)
  const hex = String(said?.key)
  if (!Number.isInteger(port) || port < 1 || port > 65535 || !/^[0-9a-f]{64}$/.test(hex)) throw new Error('no port')
  const key = Uint8Array.from({ length: 32 }, (_, at) => parseInt(hex.slice(at * 2, at * 2 + 2), 16))
  // Its port, or else its socket. Where Claude Code would hand a request to
  // the port to a proxy, the socket alone: nothing said here goes through
  // another program.
  const ways = typeof said.socket === 'string' ? [undefined, said.socket] : [undefined]
  if (await proxied($)) ways.shift()
  let why: unknown = new Error('a proxy is before its port')
  for (const socket of ways) {
    const door: Door = { port, socket, key }
    try {
      await request($, { path, door }, WHO, undefined, GREET_WAIT)
      return door
    } catch (err) {
      why = err
    }
  }
  throw why
}

/** The variable that names the proxy to which Claude Code hands what is asked
 * of this computer's own ports, if one does: `NO_PROXY` can spare them. */
async function proxied($: any): Promise<string | undefined> {
  // With both set, which one counts is Claude Code's to say.
  const told = [await $.env.get('NO_PROXY'), await $.env.get('no_proxy')].filter(Boolean)
  const spares = (hosts: string) => hosts.split(/[\s,]+/).some((host) => host === '127.0.0.1' || host === '*')
  if (told.length && told.every(spares)) return undefined
  if ((await $.env.get('HTTPS_PROXY')) || (await $.env.get('https_proxy'))) return 'HTTPS_PROXY'
  if ((await $.env.get('HTTP_PROXY')) || (await $.env.get('http_proxy'))) return 'HTTP_PROXY'
  if ((await $.env.get('ALL_PROXY')) || (await $.env.get('all_proxy'))) return 'ALL_PROXY'
  return undefined
}

/** Sends what waits for a bridge, in order, one request at a time. */
async function flush($: any, link: Link) {
  link.due = true
  if (link.sending) return
  link.sending = true
  try {
    while (link.alive && link.due && link.queue.length) {
      // As many as fit one post: one larger than that goes alone.
      const events: string[] = []
      let failure: string | undefined
      const most = link.parts ? REQUEST_MOST : PIECE_MOST
      let size = 0
      while (link.queue.length && events.length < 500) {
        const event = JSON.stringify(link.queue[0])
        if (events.length && size + event.length > most) break
        const queued = link.queue.shift() as { modelFailure?: string }
        if (queued.modelFailure) failure = queued.modelFailure
        events.push(event)
        size += event.length
      }
      // What comes from here on says for itself whether it is.
      link.due = link.queue.length > 0
      await post($, link, posted(events))
      if (failure) link.deliveredFailure = failure
      // Holds that had no bridge to ask now have this one, told of them.
      if (!link.heard) {
        link.heard = true
        for (const wake of [...wakers.values()]) wake()
      }
    }
  } catch (err) {
    drop($, link)
  } finally {
    link.sending = false
  }
}

/** Some events as a bridge takes them. */
function posted(events: string[]): string {
  return `{"copy":${JSON.stringify(copy)},"events":[${events.join(',')}]}`
}

/** Posts `body` to a bridge, in as many requests as it takes. What is too
 * much for it (one event alone, at most) is left out, and the link kept. */
async function post($: any, link: Link, body: string) {
  // Its answer to one with nothing in it says whether it takes parts.
  if (link.parts === undefined && body.length > PIECE_MOST) await postOne($, link, '', posted([]))
  if (!link.parts) {
    if (new TextEncoder().encode(body).length <= WHOLE_MOST) await postOne($, link, '', body)
    return
  }
  for (let at = 0, part = 0; at < body.length; part++) {
    let end = Math.min(at + PIECE_MOST, body.length)
    // Not between the two halves of one character.
    if (end < body.length && (body.charCodeAt(end - 1) & 0xfc00) === 0xd800) end--
    const more = end < body.length
    const query = part || more ? `&part=${part}${more ? '&more=1' : ''}` : ''
    if (!(await postOne($, link, query, body.slice(at, end)))) return
    at = end
  }
}

/** One request of a post: whether the bridge took it. Over a port `body` is
 * in a file beside the port's, for this person alone to read, and the
 * request, which another program may get, says which. */
async function postOne($: any, link: Link, query: string, body: string): Promise<boolean> {
  const asks = `/ev?copy=${copy}${query}`
  if (!link.door || link.door.socket) return took(link, await request($, link, asks, body))
  const name = `${copy}-${++left}`
  const file = `${link.path.slice(0, -'.port'.length)}.${name}.ev`
  let taken = false
  try {
    await $.fs.write(file, body)
    taken = took(link, await request($, link, `${asks}&file=${name}`, ''))
  } finally {
    // The bridge takes it away as it reads it: here it did not.
    if (!taken) await $.fs.remove(file).catch(() => undefined)
  }
  return taken
}

/** Whether a bridge took what was posted: false for what is too much for it.
 * Any other answer than those two ends the link. */
function took(link: Link, answer: any): boolean {
  if (answer.status === 413) return false
  if (!answer.ok) throw new Error(`the bridge answered ${answer.status}`)
  link.parts = JSON.parse(answer.text)?.parts === true
  return true
}

function drop($: any, link: Link) {
  if (!link.alive) return
  link.alive = false
  link.queue.length = 0
  links.delete(link.path)
  leave($, link.path)
}

/** Leaves a bridge alone for a while. */
function leave($: any, path: string) {
  failed.add(path)
  $.clock.after(RETRY_AFTER, () => failed.delete(path))
}

/** Where this process is, and the note that says so to a bridge. */
async function setup($: any) {
  if (me) return
  const pane = await $.env.get('WEZTERM_PANE')
  // On Windows a shell may set HOME too, to something else.
  const windows = (await $.env.get('OS')) === 'Windows_NT'
  const home = (windows && (await $.env.get('USERPROFILE'))) || (await $.env.get('HOME'))
  // Not in a ThinkTerm pane: there is no chat to have.
  if (!pane || !home) return
  const mux = await $.env.get('WEZTERM_UNIX_SOCKET')
  const told = await $.process.hookEnv()
  const pid = told.CLAUDE_PID
  if (!pid) return
  const dir = `${home}${CHAT_DIR}`
  const wait = windows ? waitOnWindows(await $.env.get('SystemRoot')) : ['sleep', String(LINK_WAIT)]
  const proxy = windows ? await proxied($) : undefined
  me = { pid, pane, windows, mux: mux || undefined, dir, note: `${dir}/claude-${pid}.json`, wait, proxy }
  sessionId = await $.session.id()
  await writeNote($)
}

/** What only waits, on Windows, whose own folder is `root`. Named whole: a
 * program of the name in the project's folder would be found first. */
function waitOnWindows(root: unknown): string[] | undefined {
  if (typeof root !== 'string' || !/^[A-Za-z]:\\/.test(root)) return undefined
  const program = `${root}\\System32\\WindowsPowerShell\\v1.0\\powershell.exe`
  return [program, '-NoProfile', '-NonInteractive', '-Command', `Start-Sleep -Seconds ${LINK_WAIT_WINDOWS}`]
}

async function writeNote($: any) {
  if (!me) return
  const version = await $.session.version()
  await $.fs.write(
    me.note,
    JSON.stringify({
      agent: 'claude',
      pid: Number(me.pid),
      pane: Number(me.pane),
      mux_socket: me.mux,
      version: MOD_VERSION,
      claude: version.version,
      session: sessionId,
      proxy: me.proxy,
    }),
  )
}

/** Looks for bridges listening for this process, and links to new ones. */
async function look($: any) {
  if (!me || looking) return
  looking = true
  try {
    if (!(await $.fs.exists(me.note))) await writeNote($)
    const prefix = `claude-${me.pid}-`
    const entries = await $.fs.list(me.dir)
    for (const entry of entries) {
      const name = String(entry.name)
      if (!name.startsWith(prefix) || !name.endsWith(me.windows ? '.port' : '.sock')) continue
      const path = `${me.dir}/${name}`
      if (links.has(path) || greeted.has(path) || failed.has(path)) continue
      void link($, path)
    }
  } catch (err) {
    // The folder is not there yet: no bridge has listened.
  } finally {
    looking = false
  }
}

async function link($: any, path: string) {
  let door: Door | undefined
  greeted.add(path)
  try {
    if (path.endsWith('.port')) door = await greet($, path)
    // Existing bridges need the reset before this one gets its hello.
    await resync($)
  } catch {
    leave($, path)
    return
  } finally {
    greeted.delete(path)
  }
  const link: Link = { path, door, queue: [], due: false, sending: false, collecting: false, alive: true, heard: false }
  links.set(path, link)
  try {
    const version = await $.session.version()
    // Taken in mid-turn, this mod saw no turn start: Claude says whether
    // it is busy.
    if (turnId === undefined) {
      busyUnseen = (await busyNow($)) === 'busy'
      if (busyUnseen) lookTillIdle($)
    }
    title = await keptTitle($)
    const cwd = await $.session.cwd()
    tell($, link, {
      t: 'hello',
      mod: MOD_VERSION,
      claude: version.version,
      session: sessionId,
      modelFailure: selection.failure,
      cwd,
      working: turnId !== undefined || busyUnseen,
      mode,
      title,
    })
    // Held, a prompt is answered from here too; else only in the terminal.
    for (const ask of asks.values()) tell($, link, { ...ask })
    void opsFrom($, link)
    void refresh($)
  } catch (err) {
    drop($, link)
  }
}

/** Takes the bridge's asks, as they come, until it goes. */
async function opsFrom($: any, link: Link) {
  let upTo = { bridge: '', seq: 0 }
  while (link.alive) {
    let got: any
    try {
      const answer = await request($, link, `/ops?copy=${copy}&ack=${upTo.seq}`)
      if (!answer.ok) throw new Error(`the bridge answered ${answer.status}`)
      got = JSON.parse(answer.text)
    } catch (err) {
      drop($, link)
      return
    }
    // A newer copy of this module took over (a reload): this one asks no more.
    if (got?.gone) return
    // It ends, and has nothing more: another may listen where it did soon.
    if (got?.closed) {
      drop($, link)
      done.delete(link.path)
      return
    }
    if (typeof got?.bridge === 'string' && got.bridge !== upTo.bridge) {
      const known = done.get(link.path)
      upTo = known && known.bridge === got.bridge ? known : { bridge: got.bridge, seq: 0 }
      done.set(link.path, upTo)
    }
    // The link ended meanwhile (a post failed). What this bridge asks is
    // done all the same, and known to be when a new link is asked it again;
    // one of an older ThinkTerm has no name to know it by.
    if (!link.alive && !upTo.bridge) return
    for (const op of Array.isArray(got?.ops) ? got.ops : []) {
      if (typeof op?.seq === 'number' && op.seq <= upTo.seq) continue
      if (typeof op?.seq === 'number') upTo.seq = op.seq
      void obey($, link, op)
    }
  }
}

async function obey($: any, link: Link, op: any) {
  const session = op.session ?? sessionId
  try {
    switch (op.op) {
      case 'history':
        return await history($, link, Number(op.last) || 200)
      case 'send':
        // Session tags and model acknowledgements arrived together. On an
        // older bridge use only refusals delivered before this batch.
        if (op.session == null && op.modelAck === undefined) op.modelAck = link.deliveredFailure
        return await inOrder($, () => say($, link, op, session))
      case 'interrupt':
        if (turnId === undefined) return refuse($, link, 'nothing is running')
        return await $.turn.abort({ turnId })
      case 'model':
        return await inOrder($, () => setModel($, link, op, session))
      case 'refresh':
        return await refresh($)
      default:
        return refuse($, link, `unknown ask: ${String(op.op)}`)
    }
  } catch (err) {
    refuse($, link, err, op.itemId)
  }
}

function refuse($: any, link: Link, why: unknown, itemId?: string, modelFailure?: string) {
  tell($, link, { t: 'refused', message: String((why as any)?.message ?? why), modelFailure,
    ...(itemId ? { dropped: true, itemId } : {}) })
}

/** Has `goes` go on by itself: the phone hears where it fails. */
function byItself($: any, link: Link, goes: () => Promise<void>) {
  goes().catch((err) => refuse($, link, err))
}

/** Does `goes` once what was said before it is on its way to Claude, or has
 * taken too long: words said after a change of model are for that model. */
function inOrder($: any, goes: () => Promise<void>): Promise<void> {
  const gone = lastSaid.then(goes)
  // Time spent waiting for the previous operation belongs to that operation.
  lastSaid = lastSaid.then(() => new Promise<void>((next) => {
    const late = $.clock.after(ORDER_WAIT, next)
    const onTime = () => {
      late.cancel()
      next()
    }
    gone.then(onTime, onTime)
  }))
  return gone
}

async function history($: any, link: Link, last: number) {
  const session = sessionId
  const rows = await $.session.messages({ last: Math.max(1, Math.min(ROWS_MOST, last)) })
  if (session !== sessionId) return
  // The pictures the newest calls gave back, as Claude saw them: a few,
  // newest first, within a budget of bytes.
  const pictures = new Map<string, unknown[]>()
  let room = HISTORY_PICTURES
  let bytes = HISTORY_PICTURES_MOST
  for (const row of Array.isArray(rows) ? [...rows].reverse() : []) {
    for (const use of [...(row.toolUses ?? [])].reverse()) {
      if (room <= 0 || bytes <= 0 || typeof use.tool_use_id !== 'string') continue
      const found: unknown[] = []
      imagesIn(use.result, 0, found, Math.min(room, PICTURES_TOLD))
      const fits = found.filter((part: any) => {
        const size = String(part.source?.data ?? part.data ?? '').length
        if (size > bytes) return false
        bytes -= size
        return true
      })
      if (fits.length) {
        pictures.set(use.tool_use_id, fits)
        room -= fits.length
      }
    }
  }
  // The old session's history must not replace the new conversation.
  await resync($)
  if (session !== sessionId) return
  tell($, link, {
    t: 'rows',
    session,
    asked: last,
    rows: Array.isArray(rows)
      ? rows.map((row: any) => ({
          role: row.role,
          uuid: row.uuid,
          text: slim(row.text, 0, HISTORY_KEPT),
          cutUnits: cutUnits(row.text, HISTORY_KEPT),
          tools: (row.toolUses ?? []).map((use: any) => ({
            id: use.tool_use_id,
            tool: use.tool,
            input: slim(use.input, 0, HISTORY_KEPT),
            result: slim(use.result, 0, HISTORY_KEPT),
            text: slim(use.text, 0, HISTORY_KEPT),
            error: use.isError === true,
            pictures: pictures.get(use.tool_use_id),
          })),
          results: (row.toolResults ?? []).length,
        }))
      : [],
  })
}

// Only a shortened prompt can be matched by prefix. A cut elsewhere
// (a picture, tool output or another block) says nothing about this text.
function cutUnits(content: unknown, limit: number): number | undefined {
  const text = Array.isArray(content) && content.length === 1 && content[0]?.type === 'text'
    ? content[0].text : content
  return typeof text === 'string' && text.length > limit ? text.length : undefined
}

// The session.end hook resyncs later. Check Claude itself after any wait.
async function current($: any, session: string) {
  try {
    const active = await $.session.id()
    return !!session && session === sessionId && session === active
  } catch {
    return false
  }
}

/** What was said on the phone, as typed: a command runs; else it is a prompt.
 * Done once Claude has it to do, which may be a while before it does it. */
async function say($: any, link: Link, op: any, session: string): Promise<void> {
  const text = String(op.text ?? '')
  const pictures: string[] = Array.isArray(op.pictures) ? op.pictures.map(String) : []
  const files: string[] = Array.isArray(op.files) ? op.files.map(String) : []
  // Files follow the caption, one per line.
  const words = [text, ...pictures, ...files].filter((part) => part.length).join('\n')
  if (!words.trim()) return
  const drop = (message: string) => {
    if (op.itemId) return refuse($, link, message, op.itemId)
    tell($, link, { t: 'refused', message, dropped: true, words: slim(words, 0), cutUnits: cutUnits(words, TEXT_KEPT) })
  }
  const commandDone = () => {
    if (op.itemId) tell($, link, { t: 'commandDone', itemId: op.itemId })
  }
  const typed = pictures.length || files.length ? null : /^\/(\S+)(?:\s+([\s\S]*))?$/.exec(text.trim())
  const name = typed?.[1]
  const args = typed?.[2] ?? ''
  if (name === 'model') {
    const changed = await changeModel($, link, session, async check => {
      if (!commandNames.size) await listCommands($)
      if (!commandNames.has(name)) throw new Error('The model command is unavailable in this session.')
      await check()
      await $.command.run({ command: name, args })
      // Hooks can return transcript text without running the command.
      await check()
      await models($, args.trim())
    }, op.itemId)
    if (changed) commandDone()
    return
  }
  if (name && !commandNames.size) await listCommands($)
  if (!(await current($, session))) {
    return drop('Cannot confirm the original session. Check the session before sending again.')
  }
  // One still pending has had its wait (`inOrder`); a denied one stops this.
  if (selection.failure !== undefined && op.modelAck !== selection.failure) {
    return drop('Model change not confirmed. Check the model and send the message again.')
  }
  if (name && commandNames.has(name)) {
    return byItself($, link, async () => {
      try {
        await $.command.run({ command: name, args })
      } catch (err) {
        return drop(String((err as any)?.message ?? err))
      }
      commandDone()
      if (name === 'effort') await models($)
    })
  }
  // Dispatch now, before the next model change. A refusal can arrive later.
  byItself($, link, async () => {
    let why: unknown
    try {
      why = (await $.prompt.submit({ text: words, asUser: true }))?.drop
    } catch (err) {
      why = (err as any)?.message ?? String(err)
    }
    if (why !== undefined) {
      const hint = words.trimStart().startsWith('/') ? ' For plain text, put a few words before the slash.' : ''
      drop(`Claude Code did not take it: ${String(why)}${hint}`)
    } else if (op.itemId) {
      tell($, link, { t: 'submitted', itemId: op.itemId })
    }
  })
}

function modelDenied($: any, link: Link, err: unknown, itemId?: string) {
  const modelFailure = `${copy}-${++failures}`
  selection.failure = modelFailure
  refuse($, link, err, itemId, modelFailure)
  // Other bridges share the model, but the error belongs to the sender.
  for (const other of links.values()) {
    if (other.path !== link.path) tell($, other, { t: 'modelFailure', modelFailure })
  }
  return false
}

/** A denied selection must also stop prompts already queued behind it. */
async function changeModel($: any, link: Link, session: string, apply: (check: () => Promise<void>) => Promise<void>, itemId?: string) {
  const state = selection
  const stale = () => {
    refuse($, link, 'The session changed before the model could be selected.', itemId)
    return false
  }
  if (!session || session !== sessionId) return stale()
  if (state.changing) {
    if (!(await current($, session)) || state !== selection) return stale()
    return modelDenied($, link, 'A model change is still pending. Check the model before retrying.', itemId)
  }
  const before = state.failure
  state.changing = true
  try {
    const check = async () => {
      if (!(await current($, session)) || state !== selection) throw new Error('The session changed.')
    }
    await apply(check)
    if (!(await current($, session)) || state !== selection) return stale()
    // A second selection refused during our wait is newer than this success.
    if (before && before === state.failure) {
      state.failure = undefined
      push($, { t: 'modelFailure', modelFailure: null })
    }
    return true
  } catch (err) {
    if (!(await current($, session)) || state !== selection) return stale()
    return modelDenied($, link, err, itemId)
  } finally {
    state.changing = false
  }
}

async function setModel($: any, link: Link, op: any, session: string): Promise<void> {
  const model = typeof op.model === 'string' ? op.model : ''
  const level = typeof op.effort === 'string' ? op.effort : ''
  if (model || selection.changing) {
    const changed = await changeModel($, link, session, async check => {
      await check()
      const set = await $.config.set({ key: 'model', value: model })
      if (set?.deny !== undefined) throw new Error(String(set.deny))
    })
    if (!changed) return
  }
  const other = level !== '' && level !== (effortNext ?? effort)
  if (other && !(await current($, session))) return refuse($, link, 'The session changed before effort could be set.')
  if (other) effortNext = level
  byItself($, link, async () => {
    try {
      if (other) await $.command.run({ command: 'effort', args: level })
      if (other) effort = level
    } finally {
      if (other && effortNext === level) effortNext = undefined
    }
    await models($)
  })
}

async function listCommands($: any) {
  const list = await $.command.list()
  commandNames = new Set(list.map((c: any) => String(c.name)))
  return list
}

async function refresh($: any) {
  const list = await listCommands($)
  push($, {
    t: 'commands',
    commands: list.map((c: any) => ({
      name: String(c.name),
      description: firstOf(String(c.description ?? ''), 300),
      source: c.source,
    })),
  })
  await models($)
  await usage($)
}

async function models($: any, requested?: string) {
  const rows = await $.config.list()
  const row = rows.find((r: any) => r.key === 'model')
  const model = await $.session.model()
  push($, {
    t: 'models',
    options: Array.isArray(row?.options) ? row.options : [],
    value: row?.value,
    model,
    effort,
  })
  // Claude accepts /model Opus and reports the built-in alias as opus.
  // Provider model IDs can be case-sensitive.
  const alias = requested?.toLowerCase()
  const listed = alias && /^(?:sonnet|opus|haiku|fable|best|opusplan|default)(?:\[1m\])?$/.test(alias)
    && Array.isArray(row?.options) && row.options.includes(alias)
  if (requested && requested !== model && requested !== row?.value &&
      !(listed && alias === row?.value) && !(alias === 'default' && row?.value === 'Default (recommended)')) {
    throw new Error('Claude did not confirm the requested model.')
  }
}

/** What Claude says it is doing: busy, waiting or idle; none where it does
 * not say. */
async function busyNow($: any): Promise<string | undefined> {
  try {
    return (await $.session.info())?.state?.status
  } catch {
    return undefined
  }
}

/** Busy when this mod came in, with no turn of ours seen to end (a turn
 * that ends tells it all the same; a background agent's work does not):
 * told as done once Claude is no longer busy. */
function lookTillIdle($: any) {
  $.clock.after(BUSY_LOOK_EVERY, async () => {
    if (!busyUnseen) return
    const status = await busyNow($)
    if (status === 'busy' || status === 'waiting') return lookTillIdle($)
    busyUnseen = false
    if (turnId === undefined && links.size) push($, { t: 'turn', phase: 'end', turn: '' })
  })
}

/** How full the context is, what fills it as /context reckons it (its
 * local estimate: no request is sent for it), and what the session cost. */
async function usage($: any) {
  let used: any
  try {
    used = await $.session.usage({ breakdown: 'summary' })
  } catch {
    // A Claude Code that breaks nothing down.
    used = await $.session.usage()
  }
  const breakdown = used.context?.breakdown
  const parts = Array.isArray(breakdown?.categories)
    ? breakdown.categories.slice(0, 40).map((c: any) => ({
        name: firstOf(String(c.name ?? ''), 100),
        tokens: c.tokens,
        kind: c.kind,
      }))
    : undefined
  push($, {
    t: 'usage',
    tokens: used.context?.tokens,
    window: used.context?.window,
    percent: used.context?.percent,
    parts,
    compacts_at: breakdown?.isAutoCompactEnabled ? breakdown.autoCompactThreshold : undefined,
    cost: used.cost?.usd,
    // The plan's windows, as the last answer told them: none with an API key.
    limits: Array.isArray(used.rateLimits)
      ? used.rateLimits.slice(0, 8).map((l: any) => ({
          kind: String(l.kind ?? '').slice(0, 40),
          percent: l.percentUsed,
          resets: typeof l.resetsAt === 'string' ? l.resetsAt.slice(0, 40) : undefined,
        }))
      : undefined,
  })
}

/** The session was cleared or another taken up: the chat starts over. */
async function resync($: any) {
  const now = await $.session.id()
  if (now === sessionId) return
  sessionId = now
  lastSaid = Promise.resolve()
  selection = { changing: false }
  turnId = undefined
  asks.clear()
  await writeNote($)
  push($, { t: 'reset', session: sessionId })
  // The session taken up has its own name, or none.
  title = undefined
  await tellTitle($)
}

/** The session's name as its transcript keeps it: the last `custom-title`
 * line, looked for from the end. Null when it has none, or it cannot be read. */
async function keptTitle($: any): Promise<string | null> {
  try {
    const path = (await $.session.info())?.transcriptPath
    if (!path) return null
    let end: number = (await $.fs.stat(path)).size
    let looked = 0
    while (end > 0 && looked < TITLE_LOOK_MOST) {
      const offset = Math.max(0, end - TITLE_CHUNK)
      const text: string = await $.fs.read(path, { offset, length: end - offset })
      const lines = text.split('\n')
      // The first line may start before the read: it is read whole next.
      for (let at = lines.length - 1; at >= (offset > 0 ? 1 : 0); at--) {
        const line = lines[at] ?? ''
        if (!line.includes('"custom-title"')) continue
        try {
          const row = JSON.parse(line)
          if (row?.type === 'custom-title' && typeof row.customTitle === 'string') {
            return row.customTitle.trim() || null
          }
        } catch {
          // A line cut where the file is still being written.
        }
      }
      looked += end - offset
      end = offset > 0 ? offset + TITLE_OVERLAP : 0
    }
  } catch {
    // No transcript here (a session that keeps none): no name.
  }
  return null
}

/** Tells the bridges the session's name when it changed: `said` where a hook
 * gave it, else as the transcript keeps it. */
async function tellTitle($: any, said?: unknown) {
  const now = typeof said === 'string' ? said.trim() || null : await keptTitle($)
  if (now === title) return
  title = now
  push($, { t: 'title', title })
}

function noteMode($: any, now: unknown) {
  if (typeof now !== 'string' || now === mode) return
  mode = now
  push($, { t: 'mode', mode })
}

/** Whether `asked` (a prompt's input) is `checked` (a call's), all it says
 * the same; the call's may say more, as filled in. */
function covers(checked: any, asked: any): boolean {
  if (asked === null || typeof asked !== 'object' || checked === null || typeof checked !== 'object') {
    return JSON.stringify(checked) === JSON.stringify(asked)
  }
  return Object.keys(asked).every((key) => JSON.stringify(checked[key]) === JSON.stringify(asked[key]))
}

/** The call a permission prompt is about: the one decided last of its tool,
 * loop and input that no other prompt took. None: a key of its own. */
function callOf(e: any): string | undefined {
  const tool = String(e.tool_name ?? '')
  const agent = typeof e.agent_id === 'string' ? e.agent_id : undefined
  for (let at = checks.length - 1; at >= 0; at--) {
    const check = checks[at]
    if (!check || check.claimed || settled.has(check.id)) continue
    if (check.tool !== tool || check.agent !== agent || !covers(check.input, e.tool_input)) continue
    check.claimed = true
    return check.id
  }
  return undefined
}

let asked = 0

/**
 * Waits, with no bridge to ask, until one links, `key` is answered or
 * `signal` aborts: whether to hold on. The wait is a child's (`sleep`), a
 * `$` call, as a hook's own time is ten seconds and a `$.clock` wait spends
 * it. False with none to run: the terminal alone answers.
 */
async function untilLinked($: any, key: string, signal: AbortSignal | undefined): Promise<boolean> {
  if (!me?.wait) return false
  try {
    const child = $.process.spawn({ argv: me.wait })
    wakers.set(key, () => void child.return?.(undefined))
    for await (const _ of child) {
      // It says nothing.
    }
  } catch (err) {
    return false
  } finally {
    wakers.delete(key)
  }
  if (settled.has(key) || signal?.aborted) return false
  if (links.size) return true
  // Slept the whole wait: on while Claude still waits on a person, which
  // a prompt answered by a hook copy since reloaded leaves it not.
  return (await busyNow($)) === 'waiting'
}

/**
 * A permission prompt or a question, put to the phone as well as the
 * terminal: held, whether a chat is open now or not, so a phone that opens
 * one later can still answer. The terminal's answer ends the hold.
 */
async function hold($: any, e: any, next: any) {
  const signal: AbortSignal | undefined = next.signal
  const tool = String(e.tool_name ?? '')
  const key = callOf(e) ?? `ask-${Date.now().toString(36)}-${++asked}`
  const remember = Array.isArray(e.permission_suggestions) && e.permission_suggestions.length > 0
  const remembers = remember ? slim(e.permission_suggestions, 0) : undefined
  let cut = false
  const input = slim(e.tool_input, 0, TEXT_KEPT, () => (cut = true))
  const ask: Ask = { t: 'ask', key, tool, input, cut, mode: e.permission_mode, remember, remembers, held: true }
  noteMode($, e.permission_mode)
  asks.set(key, ask)
  // Not in a ThinkTerm pane: no bridge will come.
  if (!me) {
    ask.held = false
    return undefined
  }
  push($, ask)
  let turn = 0
  while (!settled.has(key) && !signal?.aborted) {
    if ((next.budget?.remainingMs ?? Infinity) < HOLD_SPARE) break
    const live = [...links.values()].filter((l) => l.alive)
    if (!live.length) {
      if (await untilLinked($, key, signal)) continue
      break
    }
    const link = live[turn++ % live.length]
    if (!link) break
    let got: any
    try {
      const wait = live.length > 1 ? 1 : ANSWER_WAIT
      // As it is sent: this sign, too, is escaped in an address.
      const named = encodeURIComponent(key).replaceAll("'", '%27')
      const answer = await request($, link, `/answer?key=${named}&wait=${wait}&copy=${copy}`)
      if (!answer.ok) throw new Error(`the bridge answered ${answer.status}`)
      got = JSON.parse(answer.text)
    } catch (err) {
      drop($, link)
      continue
    }
    // The chat there ends, and the ask waits on for the next.
    if (got?.closed) {
      drop($, link)
      continue
    }
    if (got?.gone) break
    const reply = got?.answer
    if (!reply) continue
    settle($, key)
    if (signal?.aborted) return undefined
    if (reply.behavior === 'deny') {
      return { decision: { behavior: 'deny', message: String(reply.message ?? 'Declined on the phone.') } }
    }
    // Only relay an explicit approval. Leave an unrecognized answer to Claude.
    if (reply.behavior !== 'allow') return undefined
    const decision: any = { behavior: 'allow' }
    if (reply.answers && typeof reply.answers === 'object') decision.updatedInput = { ...e.tool_input, answers: reply.answers }
    // "For this session" on the phone: what the prompt offers to remember,
    // for this session only, never written to a settings file.
    if (reply.session === true && Array.isArray(e.permission_suggestions)) {
      decision.updatedPermissions = e.permission_suggestions.map((update: any) => ({ ...update, destination: 'session' }))
    }
    return { decision }
  }
  // Answered in the terminal, or the turn stopped: the phone's card goes.
  if (signal?.aborted) settle($, key)
  ask.held = false
  return undefined
}

function settle($: any, key: string) {
  settled.add(key)
  wakers.get(key)?.()
  if (asks.delete(key)) push($, { t: 'resolved', key })
}

export const register: Register = (on) => {
  on('session.start', async ($, e, next) => {
    const started = await next(e)
    try {
      // A `claude -p` run (one a session started, say) is no chat: only the
      // session a person sees in the pane is followed.
      if (e.isInteractive) await setup($)
      if (me && !watching) {
        watching = true
        $.clock.every(LOOK_EVERY, () => look($))
        void look($)
      }
    } catch (err) {
      // Without where it is, the session goes on as it would without the mod.
    }
    return started
  })

  on('session.end', async ($, e, next) => {
    // A /clear or a /resume: the chat follows the session taken up.
    if (e.reason === 'clear' || e.reason === 'resume') {
      $.clock.after(300, () => resync($))
    }
    return next(e)
  })

  on('turn.start', async ($, e, next) => {
    if (e.agentId === undefined) {
      turnId = e.turnId
      busyUnseen = false
      if (links.size) {
        push($, { t: 'turn', phase: 'start', turn: e.turnId })
        void resync($)
      }
    }
    return next(e)
  })

  on('turn.step', async function* ($, e, next) {
    if (typeof e.effort === 'string' && e.agentId === undefined && e.effort !== effort) {
      effort = e.effort
      // The phone's model menu says how hard it thinks.
      if (links.size) void models($).catch(() => undefined)
    }
    if (e.agentId !== undefined || !links.size) return yield* next(e)
    const turn = e.turnId
    const step = e.index
    const stream = next(e)
    for (;;) {
      const piece = await stream.next()
      if (piece.done) return piece.value
      const chunk: any = piece.value
      if (chunk.kind === 'text' || chunk.kind === 'thinking') {
        push($, { t: 'chunk', turn, step, index: chunk.index, kind: chunk.kind, text: chunk.text })
      } else if (chunk.kind === 'tool') {
        push($, { t: 'chunk', turn, step, index: chunk.index, kind: 'tool', id: chunk.id, name: chunk.name })
      } else if (chunk.kind === 'stop') {
        push($, { t: 'step', turn, step, stop: chunk.stopReason })
      }
      yield piece.value
    }
  })

  on('turn.complete', async ($, e, next) => {
    if (e.agentId === undefined) {
      if (turnId === e.turnId) turnId = undefined
      busyUnseen = false
      for (const key of [...asks.keys()]) settle($, key)
      if (links.size) {
        push($, { t: 'turn', phase: 'end', turn: e.turnId, ms: e.durationMs, aborted: e.isAborted, reason: e.reason })
        void usage($).catch(() => undefined)
      }
    }
    return next(e)
  })

  on('tool.check', async ($, e, next) => {
    // Observe calls for the phone's prompt. Claude Code decides whether
    // they may run, including Read calls for pictures sent by the phone.
    if (e.tool_use_id) {
      checks.push({ id: e.tool_use_id, tool: e.tool, input: e.input, agent: e.agentId, claimed: false })
      if (checks.length > 64) checks.splice(0, checks.length - 64)
    }
    return next(e)
  })

  // How a call ended, with what the tool kept of it (its output, a change's
  // patch). Not a `tool.call` hook: one there, even one that only passes the
  // call on, keeps a command from moving to the background.
  on('classic.PostToolUse', async ($, e, next) => {
    const ended: any = e
    if (ended.tool_use_id) settle($, ended.tool_use_id)
    if (links.size && !ended.agent_id) {
      push($, { t: 'done', id: ended.tool_use_id, tool: ended.tool_name, result: slim(ended.tool_response, 0) })
    }
    return next(e)
  })

  on('classic.PostToolUseFailure', async ($, e, next) => {
    const ended: any = e
    if (ended.tool_use_id) settle($, ended.tool_use_id)
    if (links.size && !ended.agent_id) {
      push($, {
        t: 'done',
        id: ended.tool_use_id,
        tool: ended.tool_name,
        failed: shortText(ended.error) ?? 'failed',
        interrupted: ended.is_interrupt === true,
      })
    }
    return next(e)
  })

  // A call allowed in the terminal runs before its result is kept: the pill
  // that offers to move it to the background says it runs, so its prompt,
  // shown on the phone too, is no longer waiting there.
  on('ui.render', { component: 'ToolProgress' }, ($, e, next) => {
    const id = (e as any).props?.tool_use_id
    if (typeof id === 'string' && asks.has(id)) settle($, id)
    return next(e)
  })

  on('classic.PermissionRequest', async ($, e, next) => {
    // The person's own hooks (their settings', beneath the mod) answer first,
    // as they would without it: the phone is asked only what they leave to a
    // person, and never lets pass what they refuse.
    const theirs: any = await next(e)
    if (theirs?.decision !== undefined || theirs?.block !== undefined || theirs?.preventContinuation) return theirs
    if (next.signal?.aborted) return theirs
    let held: any
    try {
      held = await hold($, e, next)
    } catch (err) {
      held = undefined
    }
    return held ?? theirs
  })

  on('classic.UserPromptSubmit', async ($, e, next) => {
    noteMode($, (e as any).permission_mode)
    const said = (e as any).session_title
    if (links.size && typeof said === 'string') void tellTitle($, said)
    return next(e)
  })

  on('classic.SessionStart', async ($, e, next) => {
    const said = (e as any).session_title
    if (links.size && typeof said === 'string') void tellTitle($, said)
    return next(e)
  })

  // Renamed in the terminal: the name is kept in the transcript as it runs.
  on('command.run', { command: 'rename' }, async ($, e, next) => {
    const ran = await next(e)
    if (links.size) $.clock.after(300, () => tellTitle($))
    return ran
  })

  on('classic.Stop', async ($, e, next) => {
    noteMode($, (e as any).permission_mode)
    return next(e)
  })

  on('session.append', async ($, e, next) => {
    const session = sessionId
    const kept: any = await next(e)
    const message: any = kept?.message ?? e.message
    // A call's result, in any loop: its prompt, if one waits, is answered.
    if (e.door === 'tool-result' && Array.isArray(message?.content)) {
      for (const block of message.content) {
        if (typeof block?.tool_use_id === 'string') settle($, block.tool_use_id)
      }
    }
    if (links.size && e.agentId === undefined && DOORS.includes(e.door)) {
      const origin: any = e.origin
      const content = message.content
      if (session !== sessionId) return kept
      push($, {
        t: 'row',
        door: e.door,
        uuid: kept?.uuid ?? e.uuid,
        type: message.type,
        name: message.name,
        role: message.role,
        meta: message.isMeta === true,
        origin: origin?.kind,
        // This mod's own prompt (what the phone said), told apart.
        ours: origin?.kind === 'plugin' && origin?.name === NAME,
        content: slim(content, 0),
        cutUnits: e.door === 'prompt' ? cutUnits(content, TEXT_KEPT) : undefined,
        pictures: e.door === 'tool-result' ? picturesOf(message.content) : undefined,
      })
    }
    return kept
  })

  on('session.compact', async ($, e, next) => {
    const done = await next(e)
    if (links.size) {
      push($, { t: 'compacted' })
      void usage($).catch(() => undefined)
    }
    return done
  })
}
