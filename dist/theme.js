// The light and dark themes, on every page. A visitor who hasn't chosen
// follows their system. Loaded in <head> without defer, so that a theme
// chosen earlier is there before the page is first drawn.
(() => {
  const root = document.documentElement;
  const systemLight = matchMedia("(prefers-color-scheme: light)");

  // Storage can be blocked: the choice then lasts until the page is left.
  const load = () => {
    try {
      return localStorage.getItem("theme");
    } catch {
      return null;
    }
  };
  const save = (theme) => {
    try {
      if (theme) localStorage.setItem("theme", theme);
      else localStorage.removeItem("theme");
    } catch {}
  };

  const apply = (theme) => {
    if (theme === "light" || theme === "dark") root.dataset.theme = theme;
    else delete root.dataset.theme;
  };
  const system = () => (systemLight.matches ? "light" : "dark");
  const current = () => root.dataset.theme || system();

  apply(load());

  document.addEventListener("DOMContentLoaded", () => {
    const button = document.getElementById("theme-toggle");
    // The button says which theme it changes to
    const label = () => {
      const text = current() === "dark" ? button.dataset.toLight : button.dataset.toDark;
      button.setAttribute("aria-label", text);
      button.title = text;
    };
    button.addEventListener("click", () => {
      const next = current() === "dark" ? "light" : "dark";
      // Back to the system's own theme: follow the system again
      const choice = next === system() ? null : next;
      apply(choice);
      save(choice);
      label();
    });
    systemLight.addEventListener("change", label);
    // Changed in another tab
    addEventListener("storage", (event) => {
      if (event.key !== "theme" && event.key !== null) return;
      apply(event.newValue);
      label();
    });
    label();
    button.hidden = false;
  });
})();
