// Loaded with NODE_OPTIONS=--require into every program the case's core starts. It makes a Pi entry point
// wait before it starts, as a cold, busy machine does right after a boot. Everything else is untouched.
const delay = Number(process.env.HARNESS_PI_START_DELAY_MS || 0);
if (delay > 0 && /pi-coding-agent[\\/]dist[\\/]bundle[\\/]cli\.js$/.test(process.argv[1] || '')) {
  Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, delay);
}
