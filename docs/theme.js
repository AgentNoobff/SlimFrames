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
  setTheme()
  preference.addEventListener("change", setTheme)
  toggle.addEventListener("click", () => {
    chosenTheme = document.documentElement.dataset.theme === "dark" ? "light" : "dark"
    setTheme()
    try { localStorage.setItem("slimframes-theme", chosenTheme) } catch {}
  })
})
