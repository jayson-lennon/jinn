export const sampleRate = 24000
export class KantiError extends Error {
  constructor(code, message) {
    super(message)
    this.name = "KantiError"
    this.code = code
  }
}

function validate(text, seed) {
  if (typeof text !== "string" || !text.trim() || text.includes("\0"))
    throw new KantiError("TEXT", "Enter non-empty English text without NUL characters.")
  if (!Number.isInteger(seed) || seed < 0 || seed > 0xffffffff)
    throw new KantiError("SEED", "Seed must be an unsigned 32-bit integer.")
}

export function create(start, play) {
  // One active request. A thrown callback discards its worker and pending messages.
  let worker, active, idle, tail = Promise.resolve()
  function finish(err) {
    const job = active
    active = null
    if (err && worker) {
      const failed = worker
      worker = null
      failed.terminate()
    }
    worker?.unref?.()
    if (worker && (globalThis.Deno || globalThis.Bun)) {
      idle = setTimeout(() => { worker.terminate(); worker = null }, 250)
    }
    if (err) job.reject(err)
    else job.resolve()
  }
  function open() {
    const w = start()
    function fail(message) {
      if (worker !== w) return
      if (active) finish(new KantiError("WORKER", message || "Could not load the voice worker."))
      else worker = null
    }
    function receive(data) {
      if (worker !== w || !active) return
      if (data === null) return finish()
      if (typeof data === "string") return finish(new KantiError("SYNTHESIS", data))
      try { active.onSamples(data) }
      catch (err) { finish(err || new Error("Audio callback failed.")) }
    }
    if (typeof w.on === "function") {
      w.on("message", receive)
      w.on("error", e => fail(e.message))
      w.on("exit", code => fail("Voice worker exited with code " + code))
    } else {
      w.onmessage = e => receive(e.data)
      w.onerror = e => fail(e.message)
      w.onmessageerror = () => fail("Invalid voice worker message.")
    }
    return w
  }
  async function stream(text, onSamples, seed = 0x5eed1234) {
    validate(text, seed)
    if (typeof onSamples !== "function") throw new TypeError("Pass an audio callback.")
    const result = tail.then(() => new Promise((resolve, reject) => {
      clearTimeout(idle)
      active = {resolve, reject, onSamples}
      try {
        worker ??= open()
        worker.ref?.()
        worker.postMessage({text, seed})
      } catch (err) { finish(new KantiError("WORKER", err.message)) }
    }))
    tail = result.catch(() => {})
    return result
  }
  async function say(text, seed) {
    const parts = []
    let length = 0
    await stream(text, part => { parts.push(part); length += part.length }, seed)
    const output = new Int16Array(length)
    let offset = 0
    for (const part of parts) { output.set(part, offset); offset += part.length }
    return output
  }
  async function speak(text, seed = 0x5eed1234) {
    validate(text, seed)
    return play(() => say(text, seed))
  }
  return {say, stream, speak}
}

export function wav(samples) {
  const bytes = new Uint8Array(44 + samples.length * 2)
  const view = new DataView(bytes.buffer)
  const u32 = (i, n) => view.setUint32(i, n, true)
  bytes.set(new TextEncoder().encode("RIFF    WAVEfmt "))
  u32(4, bytes.length - 8)
  u32(16, 16)
  u32(20, 0x10001)
  u32(24, sampleRate)
  u32(28, sampleRate * 2)
  u32(32, 0x100002)
  bytes.set(new TextEncoder().encode("data"), 36)
  u32(40, bytes.length - 44)
  for (let i = 0; i < samples.length; i++) view.setInt16(44 + 2 * i, samples[i], true)
  return bytes
}
