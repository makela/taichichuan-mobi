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
