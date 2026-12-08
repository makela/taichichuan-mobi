// Reloads a page that waits for the next day, the one that opens the next
// class, once that day has begun: when the member comes back to the page,
// or at the time itself if it's in front and no video plays. data-in is
// how many seconds from loading the page the day begins, by the server's
// clock, so that a wrong clock here can't reload it too early.
(() => {
  const at = Date.now() + Number(document.currentScript.dataset.in) * 1000;
  const playing = () =>
    [...document.querySelectorAll("video")].some((video) => !video.paused && !video.ended);
  const reload = () => {
    if (Date.now() >= at && document.visibilityState === "visible" && !playing()) {
      location.reload();
    }
  };
  // Timers stop while the device sleeps: the checks below cover that.
  const wait = () => {
    const left = at - Date.now();
    if (left > 0) {
      setTimeout(wait, Math.min(left, 60 * 60 * 1000));
    } else {
      reload();
    }
  };
  wait();
  document.addEventListener("visibilitychange", reload);
  window.addEventListener("focus", reload);
  // Back to the page from the browser's memory, without loading it again.
  window.addEventListener("pageshow", (event) => event.persisted && reload());
})();

// When the next day begins, in the reader's own time: "today at 21:00" in
// America, "tomorrow at 4:00" in Finland, rather than the server's plain
// "tomorrow".
for (const when of document.querySelectorAll("time.opens")) {
  const at = new Date(when.dateTime);
  const day = (date) => new Date(date.getFullYear(), date.getMonth(), date.getDate()).getTime();
  const days = Math.round((day(at) - day(new Date())) / (24 * 60 * 60 * 1000));
  const text = { 0: when.dataset.today, 1: when.dataset.tomorrow }[days];
  if (text && !Number.isNaN(at.getTime())) {
    const time = new Intl.DateTimeFormat(document.documentElement.lang || undefined, {
      hour: "numeric",
      minute: "2-digit",
    }).format(at);
    when.textContent = text.replace("{time}", time);
  }
}
