const reel = document.querySelector(".replay")
const controls = reel.querySelector(".transport")
const play = reel.querySelector(".play")
const slider = reel.querySelector("input")
const clock = reel.querySelector("#time")
const canvas = reel.querySelector("canvas")
const ctx = canvas.getContext("2d", { alpha: false })
const corners = new Path2D("M21 39V21h18m402 0h18v18M21 211v18h18m402 0h18v-18")
let paper, ink, thread, accent
const duration = Number(slider.max)

for (let i = 7; i > 0; i--) {
  const outline = document.createElement("div")
  outline.className = "outline"
  outline.style.setProperty("--index", i)
  reel.append(outline)
}

function resize() {
  const width = Math.round(canvas.getBoundingClientRect().width * devicePixelRatio)
  canvas.width = width
  canvas.height = Math.round(width * 250 / 480)
  ctx.setTransform(width / 480, 0, 0, canvas.height / 250, 0, 0)
  const css = getComputedStyle(canvas)
  ;[paper, ink, thread, accent] = ["--paper", "--ink", "--thread", "--accent"]
    .map(name => css.getPropertyValue(name).trim())
  draw(slider.valueAsNumber)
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
  const t = seconds / duration
  const phase = t * Math.PI * 2
  const drift = 50 * Math.sin(phase)
  const swell = 26 * Math.sin(phase * 2)
  ctx.fillStyle = paper
  ctx.fillRect(0, 0, 480, 250)
  ctx.fillStyle = accent
  ctx.beginPath()
  ctx.arc(303 - 165 * t, 88 - 42 * Math.sin(phase / 2) + 19 * t, 39, 0, Math.PI * 2)
  ctx.fill()

  ctx.strokeStyle = thread
  ctx.lineWidth = 1.1
  ridge(18, .5, u => curve(152 + 30*u, 113, 106 + 150*u, 305 + 34*u + drift*.65,
    125 + 70*u - swell/2, 107, 80, 444, 78 + 120*u, 103 + 120*u))
  ridge(19, .74, u => curve(137 + 102*u, 55, 144 + 95*u, 159 - 66*u - drift*.55,
    105 + 95*u + swell, 63, 0, 333 - 26*u, 241 - 41*u, 124 + 131*u))
  ridge(22, 1, u => curve(154 + 172*u, 79, 137 + 85*u, 217 + 96*u + drift,
    187 + 79*u - swell*.65, 83, 47, 388, 115 + 185*u, 186 + 78*u))
  ctx.strokeStyle = ink
  ctx.lineWidth = 1.8
  ctx.stroke(corners)

  slider.style.setProperty("--progress", t * 100 + "%")
  const time = "00:" + String(Math.floor(seconds)).padStart(2, "0")
  if (clock.textContent !== time) clock.textContent = time
}

let animation
let start

function pause() {
  cancelAnimationFrame(animation)
  animation = null
  play.classList.remove("playing")
  play.setAttribute("aria-label", "Play replay example")
}

function tick(now) {
  const seconds = Math.min(duration, Math.max(0, (now - start) / 1000))
  slider.value = seconds
  draw(seconds)
  if (seconds === duration) pause()
  else animation = requestAnimationFrame(tick)
}

function resume() {
  if (slider.valueAsNumber === duration) slider.value = 0
  start = performance.now() - slider.valueAsNumber * 1000
  play.classList.add("playing")
  play.setAttribute("aria-label", "Pause replay example")
  animation = requestAnimationFrame(tick)
}

play.addEventListener("click", () => animation ? pause() : resume())

slider.addEventListener("input", () => {
  pause()
  draw(slider.valueAsNumber)
})
document.addEventListener("visibilitychange", () => {
  if (document.hidden) pause()
})
controls.hidden = false
new ResizeObserver(resize).observe(canvas)
new MutationObserver(resize).observe(document.documentElement, { attributeFilter: ["data-theme"] })
resize()

// Start the clip on the first frame of the fade, after the bounce and expansion.
reel.addEventListener("animationstart", event => {
  if (event.animationName === "reveal" && !document.hidden && !animation && !slider.valueAsNumber) resume()
})

// Give the one-time introduction a chance to be seen on shorter screens.
const intro = new IntersectionObserver(([entry]) => {
  if (!entry.isIntersecting || entry.intersectionRatio < .5 || document.hidden) return
  intro.disconnect()
  document.removeEventListener("visibilitychange", observeIntro)
  reel.classList.add("introduced")
}, { threshold: .5 })
function observeIntro() {
  intro.disconnect()
  if (!document.hidden) intro.observe(canvas)
}
document.addEventListener("visibilitychange", observeIntro)
observeIntro()
