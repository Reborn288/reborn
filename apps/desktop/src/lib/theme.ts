// Dark is the default; the user may pick light or follow the system.
export type Theme = "dark" | "light" | "system";
const KEY = "reborn-theme";
const prefersDark = () => window.matchMedia("(prefers-color-scheme: dark)");

export function theme(): Theme {
  const saved = localStorage.getItem(KEY);
  return saved === "light" || saved === "system" ? saved : "dark";
}

function apply() {
  const chosen = theme();
  document.documentElement.dataset.theme = chosen === "system" ? (prefersDark().matches ? "dark" : "light") : chosen;
}

export function setTheme(next: Theme) {
  localStorage.setItem(KEY, next);
  apply();
}

export function initTheme() {
  apply();
  prefersDark().addEventListener("change", apply);
}
