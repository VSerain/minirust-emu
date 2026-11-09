// Plays interleaved stereo float samples, converting from the track's rate to
// the output rate. Stays silent when the ring runs dry.
class EchoOutput extends AudioWorkletProcessor {
  constructor() {
    super();
    this.ring = new Float32Array(1 << 20);
    this.read = 0;
    this.write = 0;
    this.position = 0;
    this.rate = sampleRate;
    this.primed = false;
    this.port.onmessage = ({ data }) => {
      const mask = this.ring.length - 1;
      this.rate = data.rate;
      const { samples } = data;
      for (let i = 0; i < samples.length; i += 1) {
        this.ring[this.write & mask] = samples[i];
        this.write += 1;
      }
    };
  }

  process(_, outputs) {
    const [left, right] = outputs[0];
    const mask = this.ring.length - 1;
    const step = this.rate / sampleRate;
    // A small cushion absorbs scheduling jitter.
    if (!this.primed && this.write - this.read >= this.rate * 2 * 0.2) this.primed = true;
    for (let i = 0; i < left.length; i += 1) {
      if (!this.primed || this.write - this.read < 4) {
        left[i] = 0;
        if (right) right[i] = 0;
        this.primed = false;
        continue;
      }
      const f = this.position;
      const l0 = this.ring[this.read & mask];
      const r0 = this.ring[(this.read + 1) & mask];
      const l1 = this.ring[(this.read + 2) & mask];
      const r1 = this.ring[(this.read + 3) & mask];
      left[i] = l0 + (l1 - l0) * f;
      if (right) right[i] = r0 + (r1 - r0) * f;
      this.position += step;
      const whole = Math.floor(this.position);
      this.position -= whole;
      this.read += whole * 2;
    }
    return true;
  }
}

registerProcessor('echo-output', EchoOutput);
