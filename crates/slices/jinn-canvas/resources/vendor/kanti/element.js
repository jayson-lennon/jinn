import {speak} from "./index.js"

if (globalThis.customElements && !customElements.get("kanti-say")) {
  customElements.define("kanti-say", class extends HTMLElement {
    static get observedAttributes() { return ["disabled", "label"] }

    constructor() {
      super()
      const root = this.attachShadow({mode: "open"})
      this.button = document.createElement("button")
      this.button.type = "button"
      this.button.part.add("button")
      this.button.onclick = () => this.play()
      this.result = document.createElement("output")
      this.result.part.add("status")
      root.append(this.button, this.result)
    }

    connectedCallback() { this.update() }
    attributeChangedCallback() { this.update() }

    update() {
      this.button.disabled = this.busy || this.hasAttribute("disabled")
      this.button.textContent = this.busy ? "Speaking…" : this.getAttribute("label") || "Speak"
    }

    async play() {
      if (this.button.disabled) return
      this.busy = true
      this.update()
      this.result.textContent = ""
      try {
        const seed = this.hasAttribute("seed") ? Number(this.getAttribute("seed")) : undefined
        await speak(this.getAttribute("text") ?? this.textContent, seed)
        this.dispatchEvent(new CustomEvent("kanti-end", {bubbles:true}))
      } catch (error) {
        this.result.textContent = error.message
        this.dispatchEvent(new CustomEvent("kanti-error", {detail:error, bubbles:true}))
      } finally {
        this.busy = false
        this.update()
      }
    }
  })
}
