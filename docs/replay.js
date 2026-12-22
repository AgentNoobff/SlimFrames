const reel = document.querySelector(".replay")
const controls = reel.querySelector(".transport")
const play = reel.querySelector(".play")
const slider = reel.querySelector("input")
const clock = reel.querySelector("#time")
const canvas = reel.querySelector("canvas")
const sky = reel.querySelector(".sky")
const ctx = canvas.getContext("2d")
const reducedMotion = matchMedia("(prefers-reduced-motion: reduce)")
const corners = new Path2D("M21 39V21h18m402 0h18v18M21 211v18h18m402 0h18v-18")
let paper, ink, thread, far, middle
const duration = Number(slider.max)
// A history traversal can rebuild the document or restore it from the back/forward cache.
const returning = performance.getEntriesByType("navigation")[0]?.type === "back_forward"
const saved = returning ? history.state?.replay : null
let position = saved?.position ?? 0
let playing = false
let ready = false
let visible = false
let animation, start, thumbReturn

for (let i = 7; i > 0; i--) {
  const outline = document.createElement("div")
  outline.className = "outline"
  outline.style.setProperty("--index", i)
  reel.append(outline)
}

function resize() {
  const width = Math.round(canvas.getBoundingClientRect().width * devicePixelRatio)
  if (!width) return
  canvas.width = width
  canvas.height = Math.round(width * 250 / 480)
  ctx.setTransform(width / 480, 0, 0, canvas.height / 250, 0, 0)
  const css = getComputedStyle(canvas)
  ;[paper, ink, thread, far, middle] = ["--paper", "--ink", "--thread", "--far", "--middle"]
    .map(name => css.getPropertyValue(name).trim())
  draw(position)
}

// Only the first contour needs to mask the previous ridge.
function curve(y0, x1, y1, x, y, dx, dy, x2, y2, end) {
  ctx.moveTo(-1, y0)
  ctx.bezierCurveTo(x1, y1, x - dx, y + dy, x, y)
  ctx.bezierCurveTo(x + dx, y - dy, x2, y2, 481, end)
}

function ridge(count, opacity, contour) {
  ctx.beginPath()
  contour(0)
  ctx.lineTo(481, 252)
  ctx.lineTo(-1, 252)
  ctx.fillStyle = paper
  ctx.fill()
  for (let i = 1; i < count; i++) contour(i / (count - 1))
  ctx.globalAlpha = opacity
  ctx.stroke()
  ctx.globalAlpha = 1
}

function draw(seconds) {
  slider.value = seconds
  const t = seconds / duration
  const phase = t * Math.PI * 2
  const drift = 50 * Math.sin(phase)
  const swell = 26 * Math.sin(phase * 2)
  // Translate the original dot behind the ridges. Percentages use its 78-unit diameter.
  const x = 82.5 * (Math.cos(phase) - 1)
  const y = -39 * Math.sin(phase)
  sky.style.setProperty("--orbit", `translate(${100 * x / 78}%, ${100 * y / 78}%)`)
  ctx.clearRect(0, 0, 480, 250)

  ctx.strokeStyle = far
  ctx.lineWidth = 1.1
  ridge(18, .7, u => curve(152 + 30*u, 113, 106 + 150*u, 305 + 34*u + drift*.65,
    125 + 70*u - swell/2, 107, 80, 444, 78 + 120*u, 103 + 120*u))
  ctx.strokeStyle = middle
  ridge(19, .85, u => curve(137 + 102*u, 55, 144 + 95*u, 159 - 66*u - drift*.55,
    105 + 95*u + swell, 63, 0, 333 - 26*u, 241 - 41*u, 124 + 131*u))
  ctx.strokeStyle = thread
  ridge(22, 1, u => curve(154 + 172*u, 79, 137 + 85*u, 217 + 96*u + drift,
    187 + 79*u - swell*.65, 83, 47, 388, 115 + 185*u, 186 + 78*u))
  ctx.strokeStyle = ink
  ctx.lineWidth = 1.8
  ctx.stroke(corners)

  slider.style.setProperty("--progress", t * 100 + "%")
  const time = "00:" + String(Math.floor(seconds)).padStart(2, "0")
  if (clock.textContent !== time) clock.textContent = time
}

// Keep the playback position while the tab or the preview is out of view.
function syncPlayback() {
  cancelAnimationFrame(animation)
  if (ready && playing && visible && !document.hidden) {
    start = performance.now() - position * 1000
    animation = requestAnimationFrame(tick)
  }
}

function tick(now) {
  const elapsed = Math.max(position, (now - start) / 1000)
  position = elapsed % duration
  if (elapsed >= duration) {
    start = now - position * 1000
    // Animate to the underlying progress, even if playback pauses mid-return.
    if (!reducedMotion.matches) {
      thumbReturn = slider.animate([{ "--progress": "100%", offset: 0 }, {}], {
        duration: 700, easing: "cubic-bezier(.72, 0, .28, 1)"
      })
    }
  }
  draw(position)
  animation = requestAnimationFrame(tick)
}

function setPlaying(value) {
  playing = value
  play.classList.toggle("playing", playing)
  play.setAttribute("aria-label", playing ? "Pause replay example" : "Play replay example")
  syncPlayback()
}

play.addEventListener("click", () => setPlaying(!playing))

slider.addEventListener("input", () => {
  setPlaying(false)
  thumbReturn?.cancel()
  position = slider.valueAsNumber
  draw(position)
})
controls.hidden = false
setPlaying(!reducedMotion.matches && (saved?.playing ?? true))
new ResizeObserver(resize).observe(canvas)
new MutationObserver(resize).observe(document.documentElement, { attributeFilter: ["data-theme"] })
resize()

// The reveal controls timing only. It must never override a user pause or seek.
canvas.addEventListener("animationstart", event => {
  if (event.animationName === "reveal") {
    ready = true
    syncPlayback()
  }
})

function showPlayer() {
  reel.classList.remove("opening", "suspended")
  reel.classList.add("introduced")
  ready = true
}

reel.addEventListener("animationend", event => {
  if (event.animationName === "fan") showPlayer()
})

if (returning) showPlayer()

// Cross-site navigations may snapshot the history entry before pagehide.
function saveReplay() {
  history.replaceState({ ...history.state, replay: { position, playing } }, "")
}
document.addEventListener("click", event => {
  if (event.target.closest("a[href]")) saveReplay()
})

window.addEventListener("pagehide", () => {
  cancelAnimationFrame(animation)
  thumbReturn?.cancel()
  saveReplay()
})

window.addEventListener("pageshow", event => {
  if (!event.persisted) return
  showPlayer()
  resize()
  syncPlayback()
})

reducedMotion.addEventListener("change", () => {
  if (reducedMotion.matches) {
    thumbReturn?.cancel()
    showPlayer()
    setPlaying(false)
  }
})

// Give the one-time introduction a chance to be seen on shorter screens.
let canIntroduce = false
function updateVisibility() {
  if (canIntroduce && !document.hidden && !reel.classList.contains("introduced")) {
    reel.classList.add("introduced")
    if (!reducedMotion.matches) reel.classList.add("opening")
    if (getComputedStyle(canvas).animationName === "none") showPlayer()
  }
  if (reel.classList.contains("opening")) {
    reel.classList.toggle("suspended", !visible || document.hidden)
  }
  syncPlayback()
}
new IntersectionObserver(entries => {
  const entry = entries[entries.length - 1]
  visible = entry.isIntersecting && entry.intersectionRatio >= .01
  canIntroduce = visible && (entry.intersectionRatio >= .5 || entry.boundingClientRect.height > innerHeight)
  updateVisibility()
}, { threshold: [.01, .5] }).observe(canvas)
document.addEventListener("visibilitychange", updateVisibility)
