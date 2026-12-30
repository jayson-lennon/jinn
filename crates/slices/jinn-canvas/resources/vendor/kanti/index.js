import source from "./voice.js"
import {create, KantiError, sampleRate} from "./core.js"
export {KantiError, sampleRate, wav} from "./core.js"

export const workerSource = source + `
const ready = new Promise(resolve => run(resolve, (v, t) => self.postMessage(v, t)).catch(e => resolve(() => self.postMessage(String(e.message)))))
self.onmessage = e => ready.then(fn => fn(e.data))
`
let workerURL
export function setWorkerURL(url) { workerURL = url }

function start() {
  // Bun resolves the URL asynchronously. Keep one per module.
  workerURL ??= URL.createObjectURL(new Blob([workerSource], {type: "text/javascript"}))
  return new Worker(workerURL, {type: "module"})
}

let context
async function play(render) {
  if (!globalThis.navigator?.userActivation?.isActive)
    throw new KantiError("GESTURE", "Call speak() from a click, tap or key press.")
  const Audio = globalThis.AudioContext || globalThis.webkitAudioContext
  if (!Audio) throw new KantiError("AUDIO", "Web Audio is unavailable. Use say() for samples.")
  if (!context || context.state === "closed") context = new Audio()
  // Resume in the event handler, before the worker gets the request.
  let timeout
  try {
    await Promise.race([context.resume(), new Promise((_, reject) => {
      timeout = setTimeout(() => reject(new KantiError("AUDIO", "Audio is blocked. Tap to retry.")), 3000)
    })])
  } finally { clearTimeout(timeout) }
  const samples = await render()
  const buffer = context.createBuffer(1, samples.length, sampleRate)
  const channel = buffer.getChannelData(0)
  for (let i = 0; i < samples.length; i++) channel[i] = samples[i] / 32768
  const node = context.createBufferSource()
  node.buffer = buffer
  node.connect(context.destination)
  return new Promise(resolve => {
    node.onended = () => { node.disconnect(); resolve() }
    node.start()
  })
}
export const {say, stream, speak} = create(start, play)
