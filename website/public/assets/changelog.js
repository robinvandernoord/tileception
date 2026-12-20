// The changelog's before/after pictures: drag the divider, or focus the
// picture and use the arrow keys. Without this script the divider stays in
// the middle.
"use strict";

for (const $compare of document.querySelectorAll(".compare")) {
  const set_split = (percent) => {
    const clamped = Math.min(100, Math.max(0, percent));
    $compare.style.setProperty("--split", `${clamped}%`);
    $compare.setAttribute("aria-valuenow", String(Math.round(clamped)));
  };
  const follow = (event) => {
    const box = $compare.getBoundingClientRect();
    set_split(((event.clientX - box.left) / box.width) * 100);
  };

  $compare.addEventListener("pointerdown", (event) => {
    $compare.setPointerCapture(event.pointerId);
    $compare.classList.add("dragging");
    follow(event);
  });
  $compare.addEventListener("pointermove", (event) => {
    if ($compare.classList.contains("dragging")) {
      follow(event);
    }
  });
  for (const name of ["pointerup", "pointercancel"]) {
    $compare.addEventListener(name, () =>
      $compare.classList.remove("dragging"),
    );
  }
  $compare.addEventListener("keydown", (event) => {
    const now = Number($compare.getAttribute("aria-valuenow"));
    const steps = { ArrowLeft: -5, ArrowRight: 5, Home: -100, End: 100 };
    if (!(event.key in steps)) {
      return;
    }
    event.preventDefault();
    set_split(now + steps[event.key]);
  });
}

// A click on a picture or clip shows it as large as the window allows, over
// a dimmed page. A click anywhere or Escape closes it. Before/after pictures
// keep their clicks for the divider.
const $zoom = document.createElement("dialog");
$zoom.className = "cl-zoom";
$zoom.setAttribute("aria-label", "Enlarged picture");
document.body.append($zoom);
$zoom.addEventListener("click", () => $zoom.close());
$zoom.addEventListener("close", () => $zoom.replaceChildren());

function enlarge($media) {
  const $large = $media.cloneNode(false);
  $large.removeAttribute("loading");
  $large.removeAttribute("tabindex");
  $large.removeAttribute("role");
  let width = $media.naturalWidth;
  let height = $media.naturalHeight;
  if ($large instanceof HTMLVideoElement) {
    $large.autoplay = true;
    $large.muted = true;
    width = $media.videoWidth;
    height = $media.videoHeight;
  }
  if (width && height) {
    $large.style.setProperty("--aspect", String(width / height));
  }
  $zoom.replaceChildren($large);
  $zoom.showModal();
}

for (const $media of document.querySelectorAll(
  ".media > img, .media > video",
)) {
  $media.tabIndex = 0;
  $media.setAttribute("role", "button");
  $media.setAttribute("aria-haspopup", "dialog");
  $media.addEventListener("click", () => enlarge($media));
  $media.addEventListener("keydown", (event) => {
    if (event.key !== "Enter" && event.key !== " ") {
      return;
    }
    event.preventDefault();
    enlarge($media);
  });
}
