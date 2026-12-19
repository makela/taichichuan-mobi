// Reports a class's own video watched, once it has played to the end with
// most of it actually played (seeking past a part doesn't count), and then
// shows the page again: with the questions, or the class passed. While the
// video repeats, the page isn't taken from under the practice: a link in the
// note shows it again. A nudge to watch the video, not a check: see
// Members::needs_watching in members.rs.
// data-video is the start of the video's address, data-post where to report.
(() => {
  const { video: address, post } = document.currentScript.dataset;
  const video = [...document.querySelectorAll("video")].find((video) =>
    new URL(video.src, location.href).pathname.startsWith(address),
  );
  if (!video) {
    return;
  }
  // The share of the video played, from the parts the browser has played.
  const played = () => {
    let seconds = 0;
    for (let i = 0; i < video.played.length; i++) {
      seconds += video.played.end(i) - video.played.start(i);
    }
    return video.duration > 0 ? seconds / video.duration : 0;
  };
  let reported = false;
  const watched = async () => {
    if (played() < 0.9) {
      return;
    }
    if (!reported) {
      try {
        reported = (await fetch(post, { method: "POST", credentials: "same-origin" })).ok;
      } catch {
        // Offline: watching it again reports it again.
      }
    }
    if (!reported) {
      return;
    }
    if (video.loop) {
      document.querySelector(".watch-first .not-yet").hidden = true;
      document.querySelector(".watch-first .go-on").hidden = false;
    } else {
      location.reload();
    }
  };
  video.addEventListener("ended", watched);
  // A repeating video doesn't end, it goes back to the start.
  let last = 0;
  video.addEventListener("timeupdate", () => {
    if (video.loop && !reported && video.currentTime < last) {
      watched();
    }
    last = video.currentTime;
  });
})();
