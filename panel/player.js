// Plays samples as they arrive, keeping a little in hand so that a late
// packet is not heard.
class Player extends AudioWorkletProcessor {
  constructor() {
    super()
    this.size = sampleRate
    this.left = new Float32Array(this.size)
    this.right = new Float32Array(this.size)
    this.start = 0
    this.held = 0
    this.playing = false
    this.reserve = Math.round(sampleRate * 0.06)
    this.limit = Math.round(sampleRate * 0.2)
    this.port.onmessage = ({ data }) => this.take(new Int16Array(data))
  }

  take(samples) {
    for (let i = 0; i + 1 < samples.length; i += 2) {
      const at = (this.start + this.held) % this.size
      this.left[at] = samples[i] / 32768
      this.right[at] = samples[i + 1] / 32768
      if (this.held < this.size) this.held++
      else this.start = (this.start + 1) % this.size
    }
    // The two clocks drift apart, and a hidden page falls behind.
    if (this.held > this.limit) {
      const excess = this.held - this.reserve
      this.start = (this.start + excess) % this.size
      this.held -= excess
    }
  }

  process(_, [output]) {
    const [left, right] = output
    if (!this.playing && this.held >= this.reserve) this.playing = true
    for (let i = 0; i < left.length; i++) {
      if (!this.playing || this.held === 0) {
        this.playing = false
        break
      }
      left[i] = this.left[this.start]
      if (right) right[i] = this.right[this.start]
      this.start = (this.start + 1) % this.size
      this.held--
    }
    return true
  }
}

registerProcessor('player', Player)
