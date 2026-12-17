// Native disclosures keep these links usable even without the script.
for (const picker of document.querySelectorAll(".picker")) {
  const summary = picker.querySelector("summary");
  const choices = [...picker.querySelectorAll("a")];
  function close() {
    picker.open = false;
  }
  function position() {
    if (!picker.open) return;
    const { top, bottom } = summary.getBoundingClientRect();
    const below = window.innerHeight - bottom;
    const above = top > below && below < picker.querySelector("nav").scrollHeight + 16;
    picker.classList.toggle("above", above);
    picker.style.setProperty("--room", Math.max(96, (above ? top : below) - 16) + "px");
  }
  picker.addEventListener("toggle", position);
  window.addEventListener("resize", position);
  document.addEventListener("pointerdown", event => {
    if (!picker.contains(event.target)) close();
  });
  picker.addEventListener("focusout", event => {
    if (event.relatedTarget && !picker.contains(event.relatedTarget)) close();
  });
  window.addEventListener("pageshow", close);
  picker.addEventListener("keydown", event => {
    if (event.key === "Escape" && picker.open) {
      close();
      summary.focus();
      return;
    }
    if (event.altKey || event.ctrlKey || event.metaKey) return;
    if (!["ArrowDown", "ArrowUp", "Home", "End"].includes(event.key)) return;
    event.preventDefault();
    picker.open = true;
    const index = choices.indexOf(event.target);
    const last = choices.length - 1;
    const next = {
      Home: 0,
      End: last,
      ArrowDown: index === last ? 0 : index + 1,
      ArrowUp: index <= 0 ? last : index - 1,
    };
    choices[next[event.key]].focus();
  });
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
    setTimeout(() => { button.textContent = "Copy command"; }, 1600);
  };
  code.parentElement.after(button);
}
