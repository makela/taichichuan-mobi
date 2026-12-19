// The buttons under a video: its speed, and repeating it. Set in the browser
// only, and forgotten when the page is left.
for (const tools of document.querySelectorAll(".video-tools")) {
  const video = tools.parentElement.querySelector("video");
  const speeds = [...tools.querySelectorAll("[data-speed]")];
  const repeat = tools.querySelector("[data-repeat]");

  for (const button of speeds) {
    button.addEventListener("click", () => {
      // The default too, which loading the video again would return to
      video.defaultPlaybackRate = video.playbackRate = Number(button.dataset.speed);
    });
  }
  // However it was changed: the player's own menu has the speed as well
  video.addEventListener("ratechange", () => {
    for (const button of speeds) {
      button.setAttribute("aria-pressed", Number(button.dataset.speed) === video.playbackRate);
    }
  });

  repeat.addEventListener("click", () => {
    video.loop = !video.loop;
    repeat.setAttribute("aria-pressed", video.loop);
  });
}
