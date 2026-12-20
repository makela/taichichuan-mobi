// Reports a class's own video watched, once it has played to the end with
// most of it actually played (seeking past a part doesn't count), and then
// replaces what's below the class's text: with the questions, or the class
// passed. The page isn't loaded again, so that the reader's place, the full
// screen and a repeating video stay as they are. A nudge to watch the video,
// not a check: see Members::needs_watching in members.rs.
// data-video is the start of the video's address, data-post where to report,
// data-opened what to tell screen readers when the rest is replaced.
(() => {
  const { video: address, post, opened } = document.currentScript.dataset;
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
  // There before its text is, or screen readers wouldn't tell it.
  const status = document.createElement("p");
  status.className = "visually-hidden";
  status.setAttribute("role", "status");
  document.body.append(status);

  const belowText = (page) => {
    const nodes = [];
    for (let node = page.querySelector(".lesson-text")?.nextSibling; node; node = node.nextSibling) {
      nodes.push(node);
    }
    return nodes;
  };
  // Whether the page came, with the video's note gone.
  const replaceBelow = async () => {
    const reply = await fetch(location.href, { credentials: "same-origin", cache: "no-store" });
    const page = new DOMParser().parseFromString(await reply.text(), "text/html");
    const nodes = belowText(page);
    if (!reply.ok || !nodes.length || page.querySelector(".watch-first")) {
      return false;
    }
    for (const node of belowText(document)) {
      node.remove();
    }
    document.querySelector(".lesson-text").after(...nodes);
    // Scripts from a parsed page don't run, new ones do.
    for (const node of nodes) {
      const scripts = node.nodeName === "SCRIPT" ? [node] : (node.querySelectorAll?.("script") ?? []);
      for (const old of scripts) {
        const script = document.createElement("script");
        for (const { name, value } of old.attributes) {
          script.setAttribute(name, value);
        }
        old.replaceWith(script);
      }
    }
    status.textContent = opened;
    return true;
  };

  let reported = false;
  let replaced = false;
  let busy = false;
  const watched = async () => {
    if (replaced || busy || played() < 0.9) {
      return;
    }
    busy = true;
    if (!reported) {
      try {
        reported = (await fetch(post, { method: "POST", credentials: "same-origin" })).ok;
      } catch {
        // Offline: tried again after the next round, or once back online.
      }
    }
    if (reported) {
      try {
        replaced = await replaceBelow();
        if (!replaced && !video.loop) {
          // Not the page expected, e.g. logged out: shown as it is.
          location.reload();
        }
      } catch {
        // Offline, as above.
      }
    }
    busy = false;
  };
  video.addEventListener("ended", watched);
  addEventListener("online", () => {
    if (video.ended) {
      watched();
    }
  });
  // A repeating video doesn't end, it goes back to the start.
  let last = 0;
  video.addEventListener("timeupdate", () => {
    if (video.loop && video.currentTime < last) {
      watched();
    }
    last = video.currentTime;
  });
})();
