// Base-game screenshots illustrate the feature descriptions. No player data is fetched.
const stories = [
  {
    photo: "https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/346110/ss_20d4167db64362df71a16b7f29fa299439374e26.1920x1080.jpg",
    example: `<div class="location"><svg viewBox="0 0 130 130">
      <rect width="130" height="130" fill="#347d8d"/>
      <path fill="#b7bb86" d="M0 0H130V47L109 39 82 57 75 54 42 76 26 72 0 97ZM12 130L38 97 66 94 114 59 130 68V130Z"/>
      <path fill="#4a774d" d="M0 0H130V41L109 35 78 52 70 50 41 72 25 69 0 91ZM16 130L40 101 70 96 114 65 130 70V130Z"/>
      <path fill="#335342" d="M9 0H89L67 29 57 27 33 48 10 42 0 57V11ZM46 130L70 106 93 95 109 87 130 92V130Z"/>
      <path stroke="#d9ffb1" opacity=".42" fill="none" d="M4 74Q16 50 30 58T64 41L107 0M0 36L18 24 40 31 67 0M30 130Q53 109 69 105T104 82L130 77"/>
      <path stroke="#e3ffff" opacity=".3" d="M43 0V130M86 0V130M0 43H130M0 86H130"/>
      <path d="M66 55 76 74 66 69 57 74Z" fill="white" stroke="#042f38" stroke-width="2" transform="rotate(31 66 65)"/>
      <path d="M32 39l5 5-5 5-5-5Z" fill="#ffba49" stroke="#192734"/>
      </svg><b>Redwoods</b>62.4 LAT · 48.7 LON<br>14:32 · 23°C</div>`,
    tip: "Set layers separately for each map. Keep the corner view simple and show beds, caves, obelisks and resources on the full map where data is available.",
  },
  {
    photo: "https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/346110/ss_5d60317fff984fcd8d8a7bee9c51f8e0729f7e8f.1920x1080.jpg",
    title: "Follow a moving target",
    text: "Aim at a creature and click the mouse wheel. The marker follows it for 20 seconds by default. An edge indicator points the way when it leaves your view. You can also mark a spot on the ground.",
    example: '<div class="marker">Parasaur · Passive</div>',
    tip: "Try it here. Tap anywhere in the picture to place a sample ping.",
  },
  {
    photo: "https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/346110/ss_ffd48da603fa700d10738ae4ee44ce2b9113cb64.1920x1080.jpg",
    title: "Find your way back to your bag",
    text: "After you respawn, look for your last death marker in the world. It gives you a landmark for the trip back, even when trees or rocks hide the spot. It can’t keep your bag from expiring.",
    example: '<div class="marker">Last death</div>',
    tip: "Keep death bags visible in the map layers so you can check the route before leaving your bed.",
  },
  {
    photo: "https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/346110/ss_a73ab1d7971328d6bbb007714e7955fc80ac0e9a.1920x1080.jpg",
    title: "Browse while results come in",
    tip: "The patch reuses rows instead of rebuilding the entire list on every refresh.",
    text: "The server list adds matches as they arrive. Steam favorites load in the background. Filter by map and sort the results while the rest of the list fills in.",
  },
  {
    photo: "https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/346110/ss_1a7f5508e5384a759ccc83fa484db04513213698.1920x1080.jpg",
    title: "See what’s taking so long",
    tip: "The overlay hides when you switch away from ARK and returns when you switch back.",
    text: "Follow mod downloads, the server connection and map loading. A separate progress display tracks elapsed time and assets opened, even while ARK is busy loading the world.",
    example: '<div class="loading">Loading map (The Island)...<span>7 / 8 · 1,428 assets opened</span><i></i></div>',
  },
  {
    photo: "https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/346110/ss_b6e12f80b762779d72429b81f09cc1bff3a04502.1920x1080.jpg",
    title: "Spend less time reloading mods",
    tip: "The patch also changes how ARK schedules work each frame. Results depend on your hardware, map and mods.",
    text: "OpenARK reads files ahead of time and reuses work when the mod list hasn’t changed. It also spreads memory cleanup across frames to reduce pauses. We haven’t measured the speedup for v14.",
  },
];
const photo = document.querySelector("#photo");
const subject = document.querySelector("#subject");
const description = document.querySelector("#description");
const controls = document.querySelectorAll(".selector button");
const ping = document.querySelector("#ping");
ping.addEventListener("click", event => {
  const pin = document.querySelector(".marker");
  if (!pin) return;
  const x = event.detail ? event.offsetX : ping.clientWidth / 2;
  const y = event.detail ? event.offsetY : ping.clientHeight / 2;
  pin.textContent = "Ping";
  pin.style.left = Math.max(40, Math.min(ping.clientWidth - 40, x)) + "px";
  pin.style.top = Math.max(24, Math.min(ping.clientHeight - 55, y - 40)) + "px";
});
stories[0].title = subject.textContent;
stories[0].text = description.textContent;
function showStory(button) {
  const story = stories[Number(button.dataset.id)];
  for (const other of controls) other.setAttribute("aria-pressed", String(button === other));
  photo.src = story.photo;
  subject.textContent = story.title;
  description.textContent = story.text;
  document.querySelector("#tip").textContent = story.tip;
  ping.hidden = button.dataset.id !== "1";
  document.querySelector("#example").innerHTML = story.example ?? "";
  document.querySelector(".caption").textContent = story.example ? "Illustrated example" : "ARK: Survival Evolved";
}
for (const button of controls) button.addEventListener("click", () => showStory(button));
showStory(controls[0]);

function openLinkedNote() {
  if (location.hash === "#trust") document.getElementById("trust").open = true;
}
window.addEventListener("hashchange", openLinkedNote);
document.querySelector('a[href="#trust"]').addEventListener("click", () => {
  document.getElementById("trust").open = true;
});
openLinkedNote();
