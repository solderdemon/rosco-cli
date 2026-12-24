'use strict'

const $ = id => document.getElementById(id)

let socket
let about = null
let sampleRate = 48000

// Connection. A run ending closes the socket; the page stays and picks up the
// next run by itself, unless nobody sees or hears it: then the run opens a new
// page in front, and this one goes.

let returning = performance.getEntriesByType('navigation')[0]?.type === 'reload'
let replaced = false

function connect() {
  const unused = returning && document.hidden && audio?.state !== 'running'
  returning = true
  socket = new WebSocket(`ws://${location.host}/ws${unused ? '?unused' : ''}`)
  socket.binaryType = 'arraybuffer'
  socket.onmessage = ({ data }) => (typeof data === 'string' ? onEvent(JSON.parse(data)) : onData(data))
  socket.onclose = () => {
    if (replaced) return
    if (about) setStatus('ended', 'Stopped. Run the program again to continue')
    setTimeout(reconnect, 300)
  }
}

// Browsers make a WebSocket wait for seconds once a few have failed, so
// something else finds out when the next run is there.
async function reconnect() {
  try {
    await fetch('/panel.css', { cache: 'no-store' })
  } catch {
    setTimeout(reconnect, 300)
    return
  }
  connect()
}

function send(data) {
  if (socket.readyState === WebSocket.OPEN) socket.send(data)
}

function setStatus(state, words) {
  $('status').dataset.state = state
  $('status').textContent = words
}

function onEvent(event) {
  switch (event.type) {
    case 'hello':
      return onHello(event)
    case 'machine':
      sampleRate = event.sampleRate
      return
    case 'pins':
      return onPins(event)
    case 'speed':
      return event.percent >= 95
        ? setStatus('running', 'Running')
        : setStatus('slow', `Running at ${event.percent}% speed`)
    case 'replaced':
      replaced = true
      socket.close()
      setStatus('ended', 'Continued in a new tab')
      // Browsers that do not let a page close itself leave it with the words.
      return window.close()
    case 'ended':
      return setStatus('ended', 'Stopped. Run the program again to continue')
  }
}

function onHello(event) {
  // The program that serves this page was updated while it was open.
  if (about && about.version !== event.version) return location.reload()
  const has = card => event.cards.includes(card)
  about = event
  document.title = `${event.project} · rosco panel`
  $('project').textContent = event.project
  $('machine').textContent = event.machine
  setStatus('running', 'Starting')

  terminal.reset()
  clearPicture(has('video') ? 'Waiting for a picture' : 'No video card in this run')
  $('save').disabled = $('fullscreen').disabled = !has('video')
  clearScope(has('ym2149') ? '' : 'No sound card in this run')
  $('listen').disabled = !has('ym2149')
  $('headers').hidden = !has('gpio')
  $('gpio-hint').textContent = has('gpio')
    ? 'Click a pin to connect something to it'
    : 'No GPIO card in this run'
  prepareInput()
  loadWiring()
}

function onData(buffer) {
  const kind = String.fromCharCode(new Uint8Array(buffer, 0, 1)[0])
  if (kind === 'C') terminal.write(new Uint8Array(buffer, 1))
  else if (kind === 'V') nextPicture = buffer
  else if (kind === 'A') play(buffer.slice(1))
  else if (kind === 'S') takeScope(new Int16Array(buffer.slice(1)))
}

// Monitor

const picture = $('picture')
const pictureContext = picture.getContext('2d', { alpha: false })
let nextPicture = null

function clearPicture(words) {
  nextPicture = null
  pictureContext.fillRect(0, 0, picture.width, picture.height)
  $('mode').textContent = ''
  $('no-picture').textContent = words
  $('no-picture').hidden = false
}

function drawPicture(buffer) {
  const view = new DataView(buffer)
  const bits = view.getUint8(1)
  const width = view.getUint16(2, true)
  const height = view.getUint16(4, true)
  const colours = view.getUint16(6, true)
  const palette = new Uint32Array(Math.max(colours, 2))
  for (let i = 0; i < colours; i++) {
    const at = 8 + i * 3
    palette[i] =
      (0xff000000 | (view.getUint8(at + 2) << 16) | (view.getUint8(at + 1) << 8) | view.getUint8(at)) >>> 0
  }
  const data = new Uint8Array(buffer, 8 + colours * 3)

  if (picture.width !== width || picture.height !== height) {
    picture.width = width
    picture.height = height
  }
  const image = pictureContext.createImageData(width, height)
  const out = new Uint32Array(image.data.buffer)
  if (bits === 1) {
    const stride = (width + 7) >> 3
    for (let y = 0, at = 0; y < height; y++)
      for (let x = 0; x < width; x++) out[at++] = palette[(data[y * stride + (x >> 3)] >> (7 - (x & 7))) & 1]
  } else if (bits === 8) {
    for (let i = 0; i < out.length; i++) out[i] = palette[data[i]]
  } else {
    for (let i = 0; i < out.length; i++)
      out[i] = (0xff000000 | (data[i * 3 + 2] << 16) | (data[i * 3 + 1] << 8) | data[i * 3]) >>> 0
  }
  pictureContext.putImageData(image, 0, 0)
  $('mode').textContent = `${width} × ${height}`
  $('no-picture').hidden = true
}

$('save').onclick = () =>
  picture.toBlob(blob => {
    const link = document.createElement('a')
    link.href = URL.createObjectURL(blob)
    link.download = `${about?.project ?? 'rosco'}.png`
    link.click()
    setTimeout(() => URL.revokeObjectURL(link.href), 1000)
  })
$('fullscreen').onclick = () => $('screen').requestFullscreen()

// Keyboard and mouse, through the PS/2 adapter on the GPIO card. A click on the
// picture hands them to the machine and Esc brings them back.

const hasInput = () => about?.cards.includes('ps2') ?? false

// Scan codes of set 2; 0x100 stands for the 0xE0 some send first
const SCAN_CODES = {
  Escape: 0x76, F1: 0x05, F2: 0x06, F3: 0x04, F4: 0x0c, F5: 0x03, F6: 0x0b, F7: 0x83, F8: 0x0a, F9: 0x01, F10: 0x09,
  F11: 0x78, F12: 0x07, PrintScreen: 0x17c, ScrollLock: 0x7e, Pause: 0x177,
  Backquote: 0x0e, Digit1: 0x16, Digit2: 0x1e, Digit3: 0x26, Digit4: 0x25, Digit5: 0x2e, Digit6: 0x36, Digit7: 0x3d,
  Digit8: 0x3e, Digit9: 0x46, Digit0: 0x45, Minus: 0x4e, Equal: 0x55, Backspace: 0x66,
  Tab: 0x0d, KeyQ: 0x15, KeyW: 0x1d, KeyE: 0x24, KeyR: 0x2d, KeyT: 0x2c, KeyY: 0x35, KeyU: 0x3c, KeyI: 0x43, KeyO: 0x44,
  KeyP: 0x4d, BracketLeft: 0x54, BracketRight: 0x5b, Backslash: 0x5d,
  CapsLock: 0x58, KeyA: 0x1c, KeyS: 0x1b, KeyD: 0x23, KeyF: 0x2b, KeyG: 0x34, KeyH: 0x33, KeyJ: 0x3b, KeyK: 0x42,
  KeyL: 0x4b, Semicolon: 0x4c, Quote: 0x52, Enter: 0x5a,
  ShiftLeft: 0x12, IntlBackslash: 0x61, KeyZ: 0x1a, KeyX: 0x22, KeyC: 0x21, KeyV: 0x2a, KeyB: 0x32, KeyN: 0x31,
  KeyM: 0x3a, Comma: 0x41, Period: 0x49, Slash: 0x4a, ShiftRight: 0x59,
  ControlLeft: 0x14, AltLeft: 0x11, Space: 0x29, AltRight: 0x111, ControlRight: 0x114, ContextMenu: 0x12f,
  Insert: 0x170, Home: 0x16c, PageUp: 0x17d, Delete: 0x171, End: 0x169, PageDown: 0x17a,
  ArrowUp: 0x175, ArrowLeft: 0x16b, ArrowDown: 0x172, ArrowRight: 0x174,
  NumLock: 0x77, NumpadDivide: 0x14a, NumpadMultiply: 0x7c, NumpadSubtract: 0x7b, NumpadAdd: 0x79, NumpadEnter: 0x15a,
  NumpadDecimal: 0x71, Numpad0: 0x70, Numpad1: 0x69, Numpad2: 0x72, Numpad3: 0x7a, Numpad4: 0x6b, Numpad5: 0x73,
  Numpad6: 0x74, Numpad7: 0x6c, Numpad8: 0x75, Numpad9: 0x7d,
}
const CAPS_IS_A_LATCH = navigator.platform.startsWith('Mac')

const screenBox = $('screen')
const heldKeys = new Set()
const mouse = { x: 0, y: 0, buttons: 0 }
let captured = false

function prepareInput() {
  releaseInput()
  screenBox.classList.toggle('input', hasInput())
  screenBox.tabIndex = hasInput() ? 0 : -1
  showInputHint()
}

function showInputHint() {
  $('monitor').classList.toggle('captured', captured)
  $('capture-hint').textContent = !hasInput()
    ? ''
    : captured
      ? 'Esc gives your mouse and keyboard back'
      : 'Click the picture to use your mouse and keyboard there'
}

async function captureInput() {
  if (captured || !hasInput()) return
  captured = true
  screenBox.classList.add('captured')
  screenBox.focus()
  showInputHint()
  await lockPointer()
}

async function lockPointer() {
  try {
    // Without this the pointer stops at the edge of the window
    await screenBox.requestPointerLock()
  } catch {
    // Refused, for one right after Esc. The mouse still works over the page
    // and the next click tries again.
  }
}

function releaseInput() {
  if (!captured) return
  captured = false
  screenBox.classList.remove('captured')
  for (const code of heldKeys) send(JSON.stringify({ key: code, down: false }))
  heldKeys.clear()
  mouse.buttons = 0
  sendMouse()
  if (document.pointerLockElement) document.exitPointerLock()
  screenBox.blur()
  showInputHint()
}

function sendMouse() {
  const x = Math.trunc(mouse.x)
  const y = Math.trunc(mouse.y)
  mouse.x -= x
  mouse.y -= y
  send(JSON.stringify({ mouse: [x, y, mouse.buttons] }))
}

screenBox.onmousedown = event => {
  if (!hasInput()) return
  event.preventDefault()
  // The click that starts it belongs to the page
  if (!captured) return captureInput()
  setButtons(event)
  if (!document.pointerLockElement) lockPointer()
}
window.addEventListener('mousedown', event => {
  if (!screenBox.contains(event.target)) releaseInput()
})
function setButtons(event) {
  if (!captured || (event.buttons & 7) === mouse.buttons) return
  mouse.buttons = event.buttons & 7
  sendMouse()
}
window.addEventListener('mouseup', setButtons)
window.addEventListener('mousemove', event => {
  if (!captured) return
  // As far on the machine's picture as on the screen
  const scale = picture.width / picture.clientWidth
  mouse.x += event.movementX * scale
  mouse.y += event.movementY * scale
})
screenBox.oncontextmenu = event => {
  if (hasInput()) event.preventDefault()
}
document.addEventListener('pointerlockchange', () => {
  if (!document.pointerLockElement) releaseInput()
})
window.addEventListener('blur', releaseInput)

function onKey(event) {
  if (!captured) {
    if (event.target === screenBox && event.type === 'keydown' && event.key === 'Enter') captureInput()
    return
  }
  // Shortcuts of the browser and the system stay theirs
  if (event.metaKey) return
  event.preventDefault()
  event.stopPropagation()
  if (event.code === 'Escape') return event.type === 'keydown' ? releaseInput() : undefined
  const code = SCAN_CODES[event.code]
  if (!code || event.repeat) return
  if (event.code === 'CapsLock' && CAPS_IS_A_LATCH) {
    // Reported once as pressed and once as released, for every other press
    send(JSON.stringify({ key: code, down: true }))
    send(JSON.stringify({ key: code, down: false }))
    return
  }
  const down = event.type === 'keydown'
  if (down === heldKeys.has(code)) return
  if (down) heldKeys.add(code)
  else heldKeys.delete(code)
  send(JSON.stringify({ key: code, down }))
}
window.addEventListener('keydown', onKey, true)
window.addEventListener('keyup', onKey, true)

// Console

const terminal = new Terminal({
  convertEol: true,
  fontSize: 13,
  scrollback: 5000,
  fontFamily: 'ui-monospace, SFMono-Regular, Menlo, Consolas, monospace',
  theme: { background: '#14161a', foreground: '#f2f2f2', cursor: '#ff8a1f', selectionBackground: '#ff8a1f55' },
})
const fit = new FitAddon.FitAddon()
terminal.loadAddon(fit)
terminal.open($('terminal'))
terminal.onData(keys => send(new TextEncoder().encode(keys)))
new ResizeObserver(() => fit.fit()).observe($('terminal'))

// Sound. Browsers only let a page make noise after a click on it.

let audio = null
let player = null
let volume = null

async function turnOn() {
  audio = new AudioContext({ sampleRate, latencyHint: 'interactive' })
  await audio.audioWorklet.addModule('/player.js')
  player = new AudioWorkletNode(audio, 'player', { numberOfInputs: 0, outputChannelCount: [2] })
  volume = audio.createGain()
  setVolume()
  player.connect(volume).connect(audio.destination)
  await audio.resume()
}

function play(samples) {
  if (player && audio.state === 'running') player.port.postMessage(samples, [samples])
}

function setVolume() {
  // Loudness is not proportional to amplitude; squaring is close enough.
  if (volume) volume.gain.value = ($('volume').value / 100) ** 2 * 2
}

$('volume').oninput = setVolume
$('listen').onclick = async () => {
  const on = $('listen').getAttribute('aria-pressed') === 'false'
  $('listen').disabled = true
  try {
    if (on) await (audio ? audio.resume() : turnOn())
    else await audio.suspend()
    $('listen').setAttribute('aria-pressed', on)
    $('listen').textContent = on ? 'Turn sound off' : 'Turn sound on'
  } catch (error) {
    audio = player = null
    $('listen').textContent = 'No sound here. Try again'
    console.error(error)
  }
  $('listen').disabled = false
}

// Scope: the last tenth of a second of the three channels, at half the rate.

const SCOPE = 2400
const channels = [new Float32Array(SCOPE), new Float32Array(SCOPE), new Float32Array(SCOPE)]
let scopeAt = 0
let scopeStale = true

function clearScope(words) {
  for (const channel of channels) channel.fill(0)
  $('no-sound').textContent = words
  $('no-sound').hidden = !words
  scopeStale = true
}

function takeScope(samples) {
  for (let i = 0; i + 2 < samples.length; i += 3) {
    for (let c = 0; c < 3; c++) channels[c][scopeAt] = samples[i + c] / 32768
    scopeAt = (scopeAt + 1) % SCOPE
  }
  scopeStale = true
}

const scope = $('scope')
const scopeContext = scope.getContext('2d')
const COLOURS = ['--a', '--b', '--c'].map(name => getComputedStyle(document.documentElement).getPropertyValue(name))
new ResizeObserver(() => {
  scope.width = scope.clientWidth * devicePixelRatio
  scope.height = scope.clientHeight * devicePixelRatio
  scopeStale = true
}).observe(scope)

function drawScope() {
  const { width, height } = scope
  const lane = height / 3
  const scale = devicePixelRatio
  const shown = 480 // 20 ms
  scopeContext.clearRect(0, 0, width, height)
  if (!$('no-sound').hidden) return
  scopeContext.font = `${12 * scale}px ui-monospace, Menlo, monospace`
  scopeContext.lineWidth = 1.5 * scale
  channels.forEach((channel, c) => {
    const read = i => channel[(scopeAt + i) % SCOPE]
    let low = Infinity
    let high = -Infinity
    for (let i = 0; i < SCOPE; i++) {
      low = Math.min(low, read(i))
      high = Math.max(high, read(i))
    }
    const middle = (low + high) / 2
    const swing = high - low
    // Starting on a rising edge keeps a steady note still.
    let start = SCOPE - shown
    if (swing > 0.01) {
      while (start > 1 && !(read(start - 1) < middle && read(start) >= middle)) start--
      if (start <= 1) start = SCOPE - shown
    }
    const base = lane * (c + 0.5)
    const gain = (lane * 0.7) / Math.max(swing, 0.25)
    scopeContext.strokeStyle = scopeContext.fillStyle = COLOURS[c]
    scopeContext.fillText('ABC'[c], 14 * scale, base + 4 * scale)
    scopeContext.beginPath()
    const left = 36 * scale
    for (let i = 0; i < shown; i++)
      scopeContext.lineTo(
        left + ((width - left - 14 * scale) * i) / (shown - 1),
        base - (read(start + i) - (swing > 0.01 ? middle : low)) * gain,
      )
    scopeContext.stroke()
  })
}

// GPIO. Drawn like the card with the bus at the bottom: odd bits in the upper
// row, even ones below, supply at the right end of each header.

const PARTS = {
  none: ['Nothing', ''],
  led: ['LED', 'lights when the program writes 1'],
  button: ['Button', 'gives 0 while you hold it'],
  switch: ['Switch', 'click for 0, click again for 1'],
}
const SHORTEST_PRESS = 100
const pins = []
let levels = ''
let outputs = '0000'
/** What is connected to each pin: { part, on } */
let wiring = {}

const wiringKey = () => `wiring:${about.project}:${about.machine.split('_')[1]}${hasInput() ? ':ps2' : ''}`

// The PS/2 adapter takes the whole of J2
const ADAPTER_PINS = [
  'keyboard clock, out', 'keyboard data, out', 'mouse clock, out', 'mouse data, out', '', '', '', '',
  'keyboard clock', 'keyboard data', 'mouse clock', 'mouse data', '', '', '', '',
]
const taken = pin => hasInput() && pin < ADAPTER_PINS.length

function loadWiring() {
  try {
    wiring = JSON.parse(localStorage.getItem(wiringKey())) ?? {}
  } catch {
    wiring = {}
  }
  for (const pin of pins) pin.held = false
  for (const [pin, { part }] of Object.entries(wiring)) if (!Object.hasOwn(PARTS, part)) delete wiring[pin]
  for (const [pin, { part, on }] of Object.entries(wiring))
    if (part === 'switch' && on) ground(Number(pin), true)
  drawPins()
}

function saveWiring() {
  localStorage.setItem(wiringKey(), JSON.stringify(wiring))
}

const ground = (pin, held) => send(JSON.stringify({ pin, ground: held }))
const nameOf = pin => 'ABCD'[pin >> 3] + (pin & 7)

function buildHeader(name, firstPort) {
  const header = document.createElement('div')
  header.className = 'header'
  header.setAttribute('role', 'group')
  header.setAttribute('aria-label', `Header ${name}`)
  for (const port of [firstPort, firstPort + 1]) {
    const title = document.createElement('h3')
    title.className = 'port'
    title.dataset.port = port
    title.append(`Port ${'ABCD'[port]} `, document.createElement('span'))
    header.append(title)
  }
  const connector = document.createElement('h3')
  connector.className = 'supply'
  const label = document.createElement('span')
  label.textContent = name
  connector.append(label)
  header.append(connector)

  for (const row of [1, 0]) {
    for (let column = 0; column < 8; column++) header.append(buildPin(firstPort * 8 + column * 2 + row))
    for (const supply of row ? ['+5V', 'GND'] : ['GND', 'GND']) {
      const fixed = document.createElement('div')
      fixed.className = 'pin fixed'
      fixed.innerHTML = '<span class="part"></span>'
      fixed.append(supply)
      header.append(fixed)
    }
  }
  return header
}

function buildPin(pin) {
  const cell = document.createElement('div')
  cell.className = 'cell'
  const button = document.createElement('button')
  button.type = 'button'
  const part = document.createElement('span')
  part.className = 'part'
  button.append(part, nameOf(pin))
  const wire = document.createElement('button')
  wire.type = 'button'
  wire.className = 'wire'
  wire.textContent = '⋮'
  wire.setAttribute('aria-label', `Change what is on ${nameOf(pin)}`)
  wire.onclick = () => openMenu(pin, wire)
  cell.append(button, wire)
  pins[pin] = { button, wire, held: false }

  // A tap on a touchpad is over within one frame of the machine, before the
  // program can see it. No finger is that quick on a real button.
  let pressedAt = 0
  let release
  const press = held => {
    if (wiring[pin]?.part !== 'button') return
    clearTimeout(release)
    const left = pressedAt + SHORTEST_PRESS - performance.now()
    if (!held && left > 0) {
      release = setTimeout(press, left, false)
      return
    }
    if (pins[pin].held === held) return
    if (held) pressedAt = performance.now()
    pins[pin].held = held
    ground(pin, held)
    drawPins()
  }
  button.onpointerdown = event => {
    if (event.button !== 0 || wiring[pin]?.part !== 'button') return
    button.setPointerCapture(event.pointerId)
    press(true)
  }
  button.onpointerup = button.onpointercancel = () => press(false)
  button.onkeydown = event => {
    if ((event.key === ' ' || event.key === 'Enter') && !event.repeat) press(true)
  }
  button.onkeyup = button.onblur = () => press(false)
  button.oncontextmenu = event => {
    event.preventDefault()
    press(false)
    if (!taken(pin)) openMenu(pin, button)
  }
  button.onclick = () => {
    const wired = wiring[pin]
    if (wired?.part === 'button') return
    if (taken(pin)) return
    if (wired?.part !== 'switch') return openMenu(pin, button)
    wired.on = !wired.on
    ground(pin, wired.on)
    saveWiring()
    drawPins()
  }
  return cell
}

function connectPart(pin, part) {
  if (wiring[pin]?.on || pins[pin].held) ground(pin, false)
  pins[pin].held = false
  if (part === 'none') delete wiring[pin]
  else wiring[pin] = { part, on: false }
  saveWiring()
  drawPins()
}

function drawPins() {
  pins.forEach(({ button, wire, held }, pin) => {
    const { part = 'none', on = false } = wiring[pin] ?? {}
    const level = levels[pin]
    const output = outputs[pin >> 3] === '1'
    const closed = part === 'switch' ? on : held
    const led = part === 'led'
    // An input is 1 through its pull-up, which is far too weak for an LED.
    const glowing = led && level === '1' && output
    const clash = closed && output && level === '1'
    button.className = ['pin', part, glowing && 'lit', closed && 'held', clash && 'clash']
      .filter(Boolean)
      .join(' ')
    button.dataset.level = level ?? ''
    if (part === 'switch') button.setAttribute('aria-pressed', on)
    else button.removeAttribute('aria-pressed')
    wire.hidden = part !== 'button' && part !== 'switch'
    const state = level === undefined ? '' : `is ${level}`
    const extra = part === 'none' ? '' : led ? `, LED ${glowing ? 'on' : 'off'}` : `, ${part}${closed ? ' on' : ''}`
    button.setAttribute('aria-label', `${nameOf(pin)} ${state}${extra}`)
    button.title = clash
      ? `The program writes 1 to ${nameOf(pin)} while the ${part} pulls it to 0. On a real card this can damage the chip`
      : led && !output
        ? `Port ${nameOf(pin)[0]} is an input. The LED lights once the program makes it an output and writes 1`
        : `${nameOf(pin)} ${state}${taken(pin) ? `: PS/2 ${ADAPTER_PINS[pin] || 'adapter, not used'}` : ''}`
    button.setAttribute('aria-disabled', taken(pin))
  })
  for (const title of document.querySelectorAll('.port')) {
    const output = outputs[title.dataset.port] === '1'
    title.classList.toggle('out', output)
    title.lastChild.textContent = output ? 'output' : 'input'
  }
  document.querySelector('.supply span').textContent = hasInput() ? 'J2: PS/2' : 'J2'
  $('clear').hidden = $('headers').hidden || Object.keys(wiring).length === 0
}

function onPins(event) {
  levels = event.levels
  outputs = event.outputs
  drawPins()
}

$('clear').onclick = () => {
  for (const pin of Object.keys(wiring)) connectPart(Number(pin), 'none')
}

const menu = $('menu')
function openMenu(pin, anchor) {
  const title = document.createElement('p')
  title.textContent = `Connect to ${nameOf(pin)}`
  menu.replaceChildren(title)
  for (const [part, [name, effect]] of Object.entries(PARTS)) {
    const item = document.createElement('button')
    item.type = 'button'
    item.setAttribute('role', 'menuitemradio')
    item.setAttribute('aria-checked', (wiring[pin]?.part ?? 'none') === part)
    const note = document.createElement('span')
    note.className = 'note'
    note.textContent = effect
    item.append(name, ' ', note)
    item.onclick = () => {
      menu.hidePopover()
      connectPart(pin, part)
      pins[pin].button.focus()
    }
    menu.append(item)
  }
  menu.showPopover()
  const at = anchor.getBoundingClientRect()
  menu.style.left = `${Math.max(8, Math.min(at.left, innerWidth - menu.offsetWidth - 8))}px`
  menu.style.top = `${at.bottom + menu.offsetHeight + 8 < innerHeight ? at.bottom + 4 : Math.max(8, at.top - menu.offsetHeight - 4)}px`
  menu.querySelector('[aria-checked=true]').focus()
}
menu.onkeydown = event => {
  const step = { ArrowDown: 1, ArrowUp: -1 }[event.key]
  if (!step) return
  event.preventDefault()
  const items = [...menu.querySelectorAll('button')]
  items[(items.indexOf(document.activeElement) + step + items.length) % items.length].focus()
}

$('headers').append(buildHeader('J2', 0), buildHeader('J3', 2))
drawPins()

// One drawing pass per screen refresh, however much has arrived.

function draw() {
  if (nextPicture) {
    drawPicture(nextPicture)
    nextPicture = null
  }
  if (scopeStale) {
    scopeStale = false
    drawScope()
  }
  if (captured && (Math.trunc(mouse.x) || Math.trunc(mouse.y))) sendMouse()
  requestAnimationFrame(draw)
}
draw()
connect()
