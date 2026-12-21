const preference = matchMedia("(prefers-color-scheme: dark)")
let chosenTheme
try { chosenTheme = localStorage.getItem("slimframes-theme") } catch {}

function setTheme() {
  const dark = chosenTheme ? chosenTheme === "dark" : preference.matches
  document.documentElement.dataset.theme = dark ? "dark" : "light"
  document.querySelector('meta[name="theme-color"]').content = dark ? "#171b18" : "#f1eee6"
  document.querySelector(".theme")?.setAttribute("aria-pressed", dark)
}
setTheme()

document.addEventListener("DOMContentLoaded", () => {
  const toggle = document.querySelector(".theme")
  toggle.hidden = false
  const menu = document.querySelector(".menu-button")
  const nav = document.querySelector("#site-nav")
  menu.hidden = false

  function setMenu(open) {
    menu.setAttribute("aria-expanded", open)
    menu.setAttribute("aria-label", open ? "Close navigation" : "Open navigation")
    nav.classList.toggle("is-open", open)
  }
  menu.addEventListener("click", () => setMenu(!nav.classList.contains("is-open")))
  document.addEventListener("click", event => {
    if (nav.classList.contains("is-open") && !menu.contains(event.target)) setMenu(false)
  })
  document.addEventListener("keydown", event => {
    if (event.key === "Escape" && nav.classList.contains("is-open")) {
      setMenu(false)
      menu.focus()
    }
  })
  matchMedia("(min-width: 601px)").addEventListener("change", () => setMenu(false))
  window.addEventListener("pageshow", event => {
    if (!event.persisted) return
    setMenu(false)
    try { chosenTheme = localStorage.getItem("slimframes-theme") } catch {}
    setTheme()
  })

  setTheme()
  preference.addEventListener("change", setTheme)
  toggle.addEventListener("click", () => {
    chosenTheme = document.documentElement.dataset.theme === "dark" ? "light" : "dark"
    setTheme()
    try { localStorage.setItem("slimframes-theme", chosenTheme) } catch {}
  })
})
