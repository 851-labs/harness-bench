// The links work natively. Track the visible section when scrolling, too.
const sections = [...document.querySelectorAll(".sections a")].map((link) => ({
  link,
  target: document.getElementById(link.hash.slice(1)),
}));
if (sections.length) {
  let active;
  function updateSection() {
    // Use the same landing position as native fragment links, including on phones.
    const boundary = parseFloat(getComputedStyle(document.documentElement).scrollPaddingTop) + 2;
    // The final section can be shorter than the viewport on large displays.
    const atEnd = scrollY > 0 && scrollY + innerHeight >= document.documentElement.scrollHeight - 1;
    const current = atEnd
      ? sections.at(-1)
      : sections.findLast((s) => s.target.getBoundingClientRect().top <= boundary) || sections[0];
    if (current === active) return;
    active?.link.removeAttribute("aria-current");
    current.link.setAttribute("aria-current", "location");
    active = current;
  }
  window.addEventListener("scroll", updateSection, { passive: true });
  window.addEventListener("resize", updateSection);
  window.addEventListener("pageshow", updateSection);
  updateSection();
}

for (const code of document.querySelectorAll("pre code")) {
  const button = document.createElement("button");
  button.textContent = "Copy command";
  button.onclick = async () => {
    try {
      await navigator.clipboard.writeText(code.textContent);
      button.textContent = "Copied";
    } catch {
      const selection = window.getSelection();
      selection.selectAllChildren(code);
      button.textContent = "Selected";
    }
    setTimeout(() => {
      button.textContent = "Copy command";
    }, 1600);
  };
  code.parentElement.after(button);
}
