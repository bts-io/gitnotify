// Filters the list as you type: a loose, in-order match on "owner/repo" (so "pflr" finds PingFlare), best
// matches first. Hidden rows stay in the form, so a ticked repository is still submitted.
export const REPO_PICKER = `<script>
(() => {
  const q = document.getElementById("q"), list = document.getElementById("list"), none = document.getElementById("none");
  const count = document.getElementById("count"), rows = [...list.children];
  document.getElementById("bar").hidden = false;
  const score = (name, term) => {
    if (!term) return 0;
    const at = name.indexOf(term);
    if (at >= 0) return 1000 - at - name.length / 100;
    let i = 0, run = 0, best = 0;
    for (const ch of name) {
      if (ch === term[i]) { i++; run++; best = Math.max(best, run); if (i === term.length) return best - name.length / 100; }
      else run = 0;
    }
    return -1;
  };
  const show = () => {
    const term = q.value.trim().toLowerCase().replace(/\\s+/g, "");
    const ranked = rows.map((r, n) => ({ r, n, s: score(r.dataset.name, term) }))
      .sort((a, b) => (term ? b.s - a.s : 0) || a.n - b.n);
    for (const { r, s } of ranked) { r.hidden = s < 0; list.append(r); }
    none.hidden = ranked.some((x) => x.s >= 0);
    count.textContent = list.querySelectorAll("input:checked").length + " selected";
  };
  q.addEventListener("input", show);
  q.addEventListener("keydown", (e) => { if (e.key === "Enter") e.preventDefault(); });
  list.addEventListener("change", show);
  addEventListener("keydown", (e) => { if (e.key === "/" && document.activeElement !== q) { e.preventDefault(); q.focus(); } });
  show();
})();
</script>`;
