// skills-server website: copy buttons, code colouring, tabs, guide navigation and the
// .mcp.json builder. No dependencies. Every page works without it, minus these extras.
(() => {
  "use strict";

  const esc = (s) => s.replace(/[&<>"]/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;" })[c]);

  // ---------- Code colouring ----------
  // A few token classes per language. Each group index maps to a class.
  const LANGS = {
    json: { re: /("(?:[^"\\\n]|\\.)*")(?=\s*:)|("(?:[^"\\\n]|\\.)*")|(-?\b\d+(?:\.\d+)?\b|\btrue\b|\bfalse\b|\bnull\b)/g, cls: ["tok-k", "tok-s", "tok-n"] },
    sh: { re: /((?:^|(?<=\s))#.*$)|('[^'\n]*'|"(?:[^"\\\n]|\\.)*")/gm, cls: ["tok-c", "tok-s"] },
    hcl: { re: /((?:^|(?<=\s))#.*$)|("(?:[^"\\\n]|\\.)*")|(^\s*[\w.-]+(?=\s*[=:]))/gm, cls: ["tok-c", "tok-s", "tok-k"] },
    md: { re: /(^---$)|(^#{1,6} .*$)|(^[\w-]+(?=:))/gm, cls: ["tok-p", "tok-n", "tok-k"] },
  };
  LANGS.yaml = LANGS.hcl;

  function colour(text, lang) {
    const spec = LANGS[lang];
    if (!spec) return esc(text);
    let out = "";
    let last = 0;
    for (const m of text.matchAll(spec.re)) {
      out += esc(text.slice(last, m.index));
      const g = m.slice(1).findIndex((x) => x !== undefined);
      out += g >= 0 ? `<span class="${spec.cls[g]}">${esc(m[0])}</span>` : esc(m[0]);
      last = m.index + m[0].length;
    }
    return out + esc(text.slice(last));
  }

  function paint(codeEl) {
    const lang = codeEl.dataset.lang;
    if (lang) codeEl.innerHTML = colour(codeEl.textContent, lang);
  }

  // ---------- Code block bar: label and copy button ----------
  const LANG_LABELS = { sh: "Terminal", json: "JSON", hcl: "HCL", yaml: "YAML", md: "Markdown" };
  let labelCount = 0;

  function addCopy(block) {
    const code = block.querySelector("pre code") || block.querySelector("pre");
    if (!code || block.querySelector(".copy-btn")) return;
    let label = block.querySelector(".code__label");
    if (!label) {
      label = document.createElement("span");
      label.className = "code__label";
      label.textContent = LANG_LABELS[code.dataset.lang] || "";
    }
    const bar = document.createElement("div");
    bar.className = "code__bar";
    bar.appendChild(label);
    block.prepend(bar);
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = "copy-btn";
    btn.textContent = "Copy";
    label.id ||= `code-label-${++labelCount}`;
    btn.setAttribute("aria-describedby", label.id); // follows label changes in the builder
    let timer;
    btn.addEventListener("click", async () => {
      try {
        await navigator.clipboard.writeText(code.textContent.replace(/\n$/, ""));
        btn.textContent = "Copied";
        btn.dataset.done = "";
      } catch {
        btn.textContent = "Select and copy";
      }
      clearTimeout(timer);
      timer = setTimeout(() => {
        btn.textContent = "Copy";
        delete btn.dataset.done;
      }, 1800);
    });
    bar.appendChild(btn);
  }

  // ---------- Tabs (WAI-ARIA tabs pattern) ----------
  function initTabs(root) {
    const tabs = [...root.querySelectorAll('[role="tab"]')];
    const select = (tab, focus) => {
      for (const t of tabs) {
        const on = t === tab;
        t.setAttribute("aria-selected", String(on));
        t.tabIndex = on ? 0 : -1;
        document.getElementById(t.getAttribute("aria-controls")).hidden = !on;
      }
      if (focus) tab.focus();
      requestAnimationFrame(markScrollable);
    };
    for (const tab of tabs) {
      tab.addEventListener("click", () => select(tab, false));
      tab.addEventListener("keydown", (e) => {
        const i = tabs.indexOf(tab);
        const next = { ArrowRight: i + 1, ArrowLeft: i - 1, Home: 0, End: tabs.length - 1 }[e.key];
        if (next === undefined) return;
        e.preventDefault();
        select(tabs[(next + tabs.length) % tabs.length], true);
      });
    }
  }

  // ---------- Guide navigation: mark the step in view ----------
  function initToc(toc) {
    const links = new Map([...toc.querySelectorAll('a[href^="#"]')].map((a) => [a.getAttribute("href").slice(1), a]));
    const targets = [...links.keys()].map((id) => document.getElementById(id)).filter(Boolean);
    if (!("IntersectionObserver" in window) || targets.length === 0) return;
    const visible = new Set();
    const io = new IntersectionObserver(
      (entries) => {
        for (const e of entries) e.isIntersecting ? visible.add(e.target) : visible.delete(e.target);
        const current = targets.find((t) => visible.has(t));
        if (!current) return;
        for (const [id, a] of links) id === current.id ? a.setAttribute("aria-current", "true") : a.removeAttribute("aria-current");
      },
      { rootMargin: "-20% 0px -60% 0px" },
    );
    targets.forEach((t) => io.observe(t));
  }

  // ---------- ?skills= filter, same rules as src/filter.rs ----------
  // Patterns are split on commas and trimmed; "!" excludes. Globs follow the globset crate:
  // *, ?, [...] classes ([!...] or [^...] negate), {...} groups, backslash escapes, whole-name match.
  function globToRegExp(glob) {
    const reEsc = (c) => c.replace(/[.*+?^${}()|[\]\\/]/g, "\\$&");
    let re = "";
    let depth = 0;
    for (let i = 0; i < glob.length; i++) {
      const c = glob[i];
      if (c === "\\") {
        if (++i >= glob.length) throw new Error("dangling escape");
        re += reEsc(glob[i]);
      } else if (c === "*") {
        re += ".*";
      } else if (c === "?") {
        re += ".";
      } else if (c === "[") {
        let j = i + 1;
        let cls = "";
        if (glob[j] === "!" || glob[j] === "^") { cls = "^"; j++; }
        if (glob[j] === "]") { cls += "\\]"; j++; }
        while (j < glob.length && glob[j] !== "]") {
          cls += /[\\^[]/.test(glob[j]) ? "\\" + glob[j] : glob[j];
          j++;
        }
        if (j >= glob.length) throw new Error("unclosed character class; missing ']'");
        re += `[${cls}]`;
        i = j;
      } else if (c === "{") {
        depth++;
        re += "(?:";
      } else if (c === "}") {
        if (depth === 0) throw new Error("unopened alternate group; missing '{'");
        depth--;
        re += ")";
      } else {
        re += reEsc(c);
      }
    }
    if (depth) throw new Error("unclosed alternate group; missing '}'");
    return new RegExp(`^${re}$`, "s"); // throws on an invalid range such as [z-a]
  }

  function parseFilter(spec) {
    const include = [];
    const exclude = [];
    for (const raw of spec.split(",")) {
      const p = raw.trim();
      if (!p) continue;
      const wrap = (pat) => {
        try {
          return globToRegExp(pat);
        } catch (e) {
          throw new Error(`"${pat}": ${e.message}`);
        }
      };
      if (p.startsWith("!")) exclude.push(wrap(p.slice(1).trim()));
      else include.push(wrap(p));
    }
    return (name) => (include.length === 0 || include.some((r) => r.test(name))) && !exclude.some((r) => r.test(name));
  }

  // ---------- .mcp.json builder ----------
  function initBuilder(root) {
    const form = root.querySelector("form");
    const $ = (sel) => root.querySelector(sel);
    const out = {
      json: $('[data-out="json"]'),
      extra: $('[data-out="extra"]'),
      extraLabel: $('[data-out="extra-label"]'),
      note: $('[data-out="note"]'),
    };
    const filterInput = form.elements.filter;
    const filterError = $("#b-filter-error");
    const preview = $("[data-preview]");
    const summary = $("[data-summary]");
    const PLACEHOLDER_URL = "https://<url-id>.lambda-url.<region>.on.aws/mcp";
    const PLACEHOLDER_CLIENT = "<client app id>";
    const PORT = 33418;

    function endpointWithFilter(endpoint, filter) {
      const base = endpoint.trim() || PLACEHOLDER_URL;
      const spec = filter
        .split(",")
        .map((p) => p.trim())
        .filter(Boolean)
        .join(",");
      if (!spec) return base;
      // Keep commas, * and ! readable, as in the README. Encode the rest (+ would decode as a space).
      const query = encodeURIComponent(spec).replace(/%2C/g, ",");
      return `${base}${base.includes("?") ? "&" : "?"}skills=${query}`;
    }

    function render() {
      const auth = form.elements.auth.value;
      const filter = filterInput.value;
      root.querySelectorAll("[data-when]").forEach((el) => (el.hidden = el.dataset.when !== auth));

      // Filter check and preview
      let allows = () => true;
      let filterOk = true;
      try {
        allows = parseFilter(filter);
        filterError.textContent = "";
        filterInput.removeAttribute("aria-invalid");
      } catch (e) {
        filterOk = false;
        filterError.textContent = `The server would answer -32602 (invalid params): ${e.message}.`;
        filterInput.setAttribute("aria-invalid", "true");
      }
      const names = [...new Set(form.elements.names.value.split(/[\s,]+/).filter(Boolean))];
      preview.replaceChildren(
        ...names.map((n) => {
          const li = document.createElement("li");
          li.textContent = n;
          li.translate = false;
          li.dataset.on = String(filterOk && allows(n));
          return li;
        }),
      );
      const shown = filterOk ? names.filter((n) => allows(n)).length : 0;
      summary.textContent = names.length
        ? filterOk
          ? `${shown} of ${names.length} skill${names.length === 1 ? "" : "s"} visible to this project.`
          : "Fix the filter to see which skills match."
        : "Type skill names to check the filter.";

      // Config
      const url = endpointWithFilter(form.elements.endpoint.value, filterOk ? filter : "");
      const client = form.elements.client.value.trim() || PLACEHOLDER_CLIENT;
      const server = { type: "http", url };
      if (auth === "entra") {
        server.oauth = { clientId: client, callbackPort: PORT };
        server.oauthClientId = client;
        server.auth = { redirectPort: PORT };
      } else {
        server.headers = { Authorization: "Bearer ${SKILLS_MCP_TOKEN}" };
      }
      out.json.textContent = JSON.stringify({ mcpServers: { skills: server } }, null, 2);
      paint(out.json);

      if (auth === "entra") {
        out.extraLabel.textContent = "Or add it with the Claude Code CLI";
        out.extra.textContent = `claude mcp add --transport http --client-id ${client} --callback-port ${PORT} skills "${url}"`;
        out.note.textContent =
          "Claude Code reads oauth. VS Code GitHub Copilot reads oauthClientId and auth.redirectPort. Keep both, so one file works in both clients. The browser opens for the Entra login on first use.";
      } else {
        out.extraLabel.textContent = "Each user sets the token once";
        out.extra.textContent = "export SKILLS_MCP_TOKEN=$(terraform -chdir=terraform output -raw bearer_token)";
        out.note.textContent =
          "Claude Code expands ${SKILLS_MCP_TOKEN} from the environment when it starts, so you can commit the file without the token.";
      }
      paint(out.extra);
    }

    form.addEventListener("input", render);
    form.addEventListener("change", render);
    form.addEventListener("submit", (e) => e.preventDefault());
    render();
  }

  // ---------- Keyboard access to code that scrolls sideways ----------
  function markScrollable() {
    document.querySelectorAll(".code pre, .pane pre").forEach((pre) => {
      if (pre.scrollWidth > pre.clientWidth + 1) pre.tabIndex = 0;
      else pre.removeAttribute("tabindex");
    });
  }

  // ---------- Boot ----------
  document.querySelectorAll("code[data-lang]").forEach(paint);
  document.querySelectorAll(".code").forEach(addCopy);
  document.querySelectorAll("[data-tabs]").forEach(initTabs);
  document.querySelectorAll("[data-toc]").forEach(initToc);
  document.querySelectorAll("[data-builder]").forEach(initBuilder);
  markScrollable();
  let resizeTimer;
  window.addEventListener("resize", () => {
    clearTimeout(resizeTimer);
    resizeTimer = setTimeout(markScrollable, 150);
  });
  document.querySelector("[data-builder]")?.addEventListener("input", () => requestAnimationFrame(markScrollable));
})();
