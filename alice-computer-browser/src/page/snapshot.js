// Executed once per snapshot, in a private CDP world. The returned object is
// retained by the debugger. No attributes or identifiers are added to the page.
function (token, query, limit, allowUpload, allowDownload, origins = [], expectedOrigin = null, allowDrop = false) {
  // A navigation can occur between frame discovery and world creation.
  if (expectedOrigin !== null && window.origin !== expectedOrigin) return null;
  const doc = document;
  const maxOutline = 12288;
  const maxNodes = 8000;
  const maxContents = 64;
  const textChunk = 1024;
  const maxBoundaries = 12, maxFrames = 32, maxShadows = 128;
  const landmarks = new Set(["main", "section", "article", "nav", "form", "aside", "dialog"]);
  const landmarkRoles = new Set([...landmarks, "region", "navigation", "complementary", "search"]);
  const interactive = new Set([
    "button", "link", "checkbox", "radio", "switch", "menuitem", "menuitemradio",
    "menuitemcheckbox", "tab", "option", "combobox", "slider", "spinbutton", "treeitem"
  ]);
  const textTypes = new Set(["text", "search", "email", "tel", "url"]);
  const skipped = "script,style,noscript,template,object,embed,svg,[hidden],[inert],[aria-hidden=true]";
  const dropZone = "[ondrop],[ondragover],[aria-dropeffect~=copy i]";
  const control = "input,textarea,select,button,a[href],summary,[role],[tabindex],[contenteditable],[onclick],[draggable=true]," +
    dropZone;

  function wellFormed(text) {
    return text.toWellFormed ? text.toWellFormed() : text.replace(/[\uD800-\uDFFF]/gu, "\uFFFD");
  }
  function clean(value) {
    const s = String(value || "").slice(0, 1024).replace(/\s+/g, " ").trim().slice(0, 256);
    return wellFormed(s);
  }
  function documentTitle(document) {
    const title = clean(document.title);
    return /^https?:\/\//i.test(title) ? title.split(/[?#]/, 1)[0] : title;
  }
  function style(el) {
    return el.ownerDocument.defaultView.getComputedStyle(el);
  }
  function hidden(el) {
    return el.matches(skipped) || style(el).display === "none";
  }
  function visible(el) {
    return !el.closest(skipped) &&
      el.checkVisibility({ opacityProperty: true, visibilityProperty: true }) &&
      el.getClientRects().length > 0;
  }
  function sensitiveAutocomplete(el) {
    return /(^|\s)(?:current-password|new-password|one-time-code|cc-\S+)(?:\s|$)/i.test(el.getAttribute("autocomplete") || "");
  }
  function sensitive(el) {
    return el.matches("input[type=password i],input[type=file i],input[type=hidden i]") ||
      sensitiveAutocomplete(el);
  }
  function protectedField(el) {
    const labelled = el.closest("label")?.control;
    return sensitive(el) || (labelled && sensitive(labelled));
  }
  // Walk without first materializing an unbounded NodeList or innerText.
  function next(node, boundary, descend) {
    if (descend && node.firstChild) return node.firstChild;
    while (node && node !== boundary) {
      if (node.nextSibling) return node.nextSibling;
      node = node.parentNode;
    }
    return null;
  }
  function caption(el) {
    // Never derive labels from raw, potentially unprojected light children.
    if (!el || el.shadowRoot || el.isContentEditable || el.matches("input,textarea,select,iframe") ||
        el.closest(skipped) || !visible(el)) return "";
    let text = "";
    let node = el.firstChild;
    for (let n = 0; node && n < 64 && text.length < 256; n++) {
      let descend = true;
      if (node.nodeType === Node.ELEMENT_NODE) {
        descend = !node.shadowRoot && !hidden(node) && !node.isContentEditable &&
          !node.matches("input,textarea,select,iframe");
      } else if (node.nodeType === Node.TEXT_NODE && node.parentElement && visible(node.parentElement)) {
        text += " " + node.data.slice(0, 256);
      }
      node = next(node, el, descend);
    }
    return clean(text);
  }
  function nameFor(el, section = false) {
    const label = clean(el.getAttribute("aria-label"));
    if (label) return label;
    const ids = clean(el.getAttribute("aria-labelledby"));
    if (ids) {
      const tree = el.getRootNode();
      const names = ids.split(" ").slice(0, 4).map(id => caption(tree.getElementById(id)));
      const labelled = clean(names.join(" "));
      if (labelled) return labelled;
    }
    if (section) {
      const first = el.firstElementChild;
      return clean(el.getAttribute("title")) ||
        (first?.matches("h1,h2,h3,h4,h5,h6,[role=heading]") ? caption(first) : "");
    }
    return caption(el.labels?.[0]) || clean(el.getAttribute("alt")) ||
      caption(el) || clean(el.getAttribute("placeholder")) || clean(el.getAttribute("title"));
  }
  function downloadable(el) {
    if (!allowDownload || el.ownerDocument !== doc || !el.hasAttribute("download") ||
        !el.getAttribute("href")?.trim() || !el.href || el.href.length > 8192) return false;
    try {
      const url = new URL(el.href);
      return (url.protocol === "http:" || url.protocol === "https:") &&
        url.origin === window.origin && !url.username && !url.password;
    } catch {
      return false;
    }
  }
  function blocked(el) {
    return !visible(el) || el.matches(":disabled") || el.closest("[aria-disabled=true]") ||
      style(el).pointerEvents === "none";
  }
  function describe(el, includeDropFiles = allowDrop) {
    if (blocked(el)) return null;
    if (el.localName === "input" && el.type === "file") {
      const labelled = el.closest("label")?.control;
      if (!allowUpload || sensitiveAutocomplete(el) || (labelled && labelled !== el) ||
          el.readOnly || el.closest("[aria-readonly=true]") ||
          el.matches("[directory],[webkitdirectory],[mozdirectory]")) return null;
      // No value or FileList access. A file control never has a pointer action.
      return { role: "file", name: nameFor(el), actions: ["upload"], multiple: el.multiple };
    }
    if (protectedField(el)) return null;
    if (el === el.ownerDocument.documentElement) {
      const view = el.ownerDocument.defaultView;
      if (el.scrollHeight <= view.innerHeight && el.scrollWidth <= view.innerWidth) return null;
      return { role: "document", name: documentTitle(el.ownerDocument), actions: ["pointer"], pointer_kinds: ["scroll"] };
    }
    const input = el.localName === "input";
    const type = input ? el.type : "";
    const editor = el.isContentEditable && !el.parentElement?.isContentEditable;
    const field = editor || el.localName === "textarea" || textTypes.has(type);
    const role = clean(el.getAttribute("role")).toLowerCase();
    const button = el.matches("button,summary") || ["button", "image", "reset", "submit"].includes(type);
    const link = el.matches("a[href]");
    const implicit = field ? "textbox" : button ? "button" : link ? "link" :
      el.localName === "select" ? "combobox" : type;
    const acceptsDrop = el.matches(dropZone) &&
      !el.isContentEditable && !el.closest("a[href],input,textarea,select,label,[aria-readonly=true]");
    const acceptsFiles = acceptsDrop && includeDropFiles && el.ownerDocument === doc;
    if (!implicit && !interactive.has(role) && !el.hasAttribute("onclick") && el.tabIndex < 0) {
      if (!acceptsDrop && !el.matches("[draggable=true]")) return null;
      const actions = acceptsFiles ? ["pointer", "drop_files"] : ["pointer"];
      return { role: role || "generic", name: nameFor(el), actions };
    }
    const actions = ["click", "pointer"];
    if (acceptsFiles) actions.push("drop_files");
    if (field && !el.readOnly && !el.closest("[aria-readonly=true]")) actions.push("type");
    if (link && downloadable(el)) actions.push("download");
    // onclick and ARIA roles alone don't make a DOM node focusable.
    if (typeof el.focus === "function" && (editor || el.tabIndex >= 0 ||
        /^[+-]?\d+$/.test((el.getAttribute("tabindex") || "").trim()))) actions.push("press_key");
    return { role: role || implicit || "button", name: nameFor(el), actions };
  }
  function fingerprint(el, info) {
    // Reject recycled controls and links retargeted under an unchanged label.
    return JSON.stringify([info.role, info.name, info.actions, el.id, el.getAttribute("name"),
      el.getAttribute("type"), el.href, el.formAction, el.form?.action, el.getAttribute("target"),
      el.getAttribute("download"), info.multiple, el.getAttribute("accept"), el.getAttribute("capture"),
      info.actions.includes("drop_files") &&
        ["ondrop", "ondragover", "aria-dropeffect"].map(name => el.getAttribute(name))]);
  }
  // The first document and all descendant trees share one traversal budget.
  // Keep the actual parent boundary objects, never a CSS path or frame index.
  function documentScope(tree, parent = null, host = null) {
    const view = tree.defaultView;
    const url = view.location.href;
    const root = tree.documentElement;
    const entry = view.navigation?.currentEntry?.id;
    const lifecycle = view[Symbol.for("alice.page.lifecycle")] ??= (() => {
      const state = { revision: 0 };
      const invalidate = () => ++state.revision;
      for (const event of ["pagehide", "popstate", "hashchange"])
        view.addEventListener(event, invalidate, true);
      view.navigation?.addEventListener("currententrychange", invalidate, true);
      return state;
    })();
    const revision = lifecycle.revision;
    const scope = {
      tree, parent, host, frameDepth: parent ? parent.frameDepth + 1 : 0,
      shadowDepth: parent ? parent.shadowDepth : 0,
      depth: parent ? parent.depth + 1 : 0,
      sameDocument: () => tree === view.document && root === tree.documentElement &&
        url === view.location.href && entry === view.navigation?.currentEntry?.id &&
        revision === lifecycle.revision
    };
    return scope;
  }
  function boundaryAllowed(el) {
    return !el.closest(skipped + ",[aria-disabled=true],:disabled") &&
      !protectedField(el) && !el.isContentEditable && !hidden(el);
  }
  // Translate child CSS pixels by the iframe's content-box origin. A bounding
  // rectangle cannot recover an arbitrary transform; reject such boundaries.
  function frameOrigin(frame, child) {
    if (!visible(frame) || style(frame).pointerEvents === "none") return null;
    let ancestor = frame;
    for (let depth = 0; ancestor; depth++) {
      if (depth >= 128) return null;
      const s = style(ancestor);
      if ([s.transform, s.translate, s.rotate, s.scale, s.perspective, s.offsetPath]
            .some(v => v && v !== "none") || (s.zoom && s.zoom !== "normal" && Number(s.zoom) !== 1))
        return null;
      ancestor = ancestor.assignedSlot || ancestor.parentElement || ancestor.getRootNode().host;
    }
    const view = child?.defaultView;
    if (child && (!view || view.innerWidth < 1 || view.innerHeight < 1)) return null;
    const s = style(frame), rect = frame.getBoundingClientRect();
    const inset = edge => parseFloat(s["border" + edge + "Width"]) + parseFloat(s["padding" + edge]);
    const left = inset("Left"), top = inset("Top");
    const width = rect.width - left - inset("Right");
    const height = rect.height - top - inset("Bottom");
    // innerWidth/Height and clientLeft/Top round fractional CSS pixels.
    if (!Number.isFinite(width + height) || width < 1 || height < 1 ||
        (view && (Math.abs(width - view.innerWidth) > 1 || Math.abs(height - view.innerHeight) > 1)) ||
        Math.abs(frame.clientLeft - parseFloat(s.borderLeftWidth)) > 1 ||
        Math.abs(frame.clientTop - parseFloat(s.borderTopWidth)) > 1) return null;
    return { x: rect.left + left, y: rect.top + top, width, height };
  }
  function childFrame(frame, parent) {
    try {
      // contentDocument is unavailable across origins and opaque sandboxes.
      const child = frame.contentDocument;
      if (!child?.documentElement || child.defaultView.origin !== window.origin ||
          !/^(https?:\/\/|about:(?:blank|srcdoc)(?:[#?]|$))/i.test(child.URL) ||
          !boundaryAllowed(frame) || !frameOrigin(frame, child)) return null;
      return documentScope(child, parent, frame);
    } catch {
      return null; // A frame may navigate while being discovered.
    }
  }

  // Foreign frames stay opaque. Rust will independently check the committed
  // document's origin and frame identity before opening its isolated world.
  function foreignFrame(el, scope) {
    try {
      if (!Array.isArray(origins) || !origins.length || el.contentDocument !== null ||
          el.matches("[sandbox],[srcdoc],[credentialless]") || !el.getAttribute("src")?.trim() ||
          !boundaryAllowed(el)) return null;
      const src = el.src;
      if (!src || src.length > 8192) return null;
      const url = new URL(src);
      if (!["http:", "https:"].includes(url.protocol) || url.username || url.password ||
          url.origin === window.origin || !origins.includes(url.origin)) return null;
      const box = frameOrigin(el);
      if (!box) return null;
      const top = project(scope, box.x, box.y, false);
      if (!top) return null;
      const info = { role: "iframe", name: nameFor(el, true), origin: url.origin };
      // Geometry and source URLs remain private, including query strings.
      return { el, scope, info, parent: el.parentNode, src, box, top };
    } catch {
      return null;
    }
  }
  function section(el, scope) {
    const role = el.hasAttribute("role") ? clean(el.getAttribute("role")).toLowerCase() : "";
    const kind = landmarkRoles.has(role) ? role : landmarks.has(el.localName) ? el.localName : "";
    if (!kind || el.matches("input,textarea,select,button") || !boundaryAllowed(el) || !visible(el))
      return null;
    const info = { role: kind, name: nameFor(el, true) };
    return { el, scope, info, parent: el.parentNode, id: el.id };
  }

  // Read a long text node in bounded pieces, never dropping its tail or
  // splitting a surrogate pair just because a response ran out of space.
  function* textItems(node, needle) {
    let matched = false;
    for (let offset = 0; offset < node.length;) {
      // A query may begin at the end of an internal chunk. In that case
      // consume the complete match once, never an overlapping second copy.
      let text = node.substringData(offset, textChunk + needle.length);
      if (text.length > textChunk) {
        const match = text.toLowerCase().indexOf(needle, textChunk + 1 - needle.length);
        text = text.slice(0, match >= 0 && match < textChunk ? match + needle.length : textChunk);
      }
      if (offset + text.length < node.length && /[\uD800-\uDBFF]$/.test(text))
        text = text.slice(0, -1);
      const continued = matched;
      const consumed = text.length;
      // Whitespace normalization must not affect the source offset.
      if (!offset) text = text.trimStart();
      offset += consumed;
      text = text.replace(/\s+/g, " ");
      if (offset === node.length) text = text.trimEnd();
      matched = !!text && (!needle || text.toLowerCase().includes(needle));
      yield matched ? { text: wellFormed(text), continued } : null;
    }
  }

  // Pause on a node (including skipped nodes) rather than re-walking an
  // ever-growing prefix on each page. Only the unconsumed item is buffered.
  function* walk(state, scope, boundary = scope.tree) {
    const { tree, frameDepth, shadowDepth, depth } = scope;
    const { coverage } = state;
    state.trees.add(tree);
    if (scope.sameDocument && !scope.slots) state.documents.push(scope);
    const tooDeep = depth >= maxBoundaries;
    let node = boundary === tree ? tree.firstChild : boundary;
    while (node) {
      yield null;
      let descend = true;
      if (node.nodeType === Node.ELEMENT_NODE) {
        if (hidden(node)) {
          descend = false;
        } else if (node.localName === "iframe") {
          descend = false;
          if (tooDeep || coverage.frames >= maxFrames) {
            state.truncated = true;
            coverage.skipped_frames++;
          } else {
            const child = childFrame(node, scope);
            if (child) {
              coverage.frames++;
              yield* walk(state, child);
            } else {
              coverage.skipped_frames++;
              const frame = foreignFrame(node, scope);
              if (frame) yield { content: frame };
            }
          }
        } else {
          const selected = node === state.selected?.el;
          if (!selected) {
            const content = section(node, scope);
            if (content) yield { content };
          }
          if (node.shadowRoot?.mode === "open") {
            descend = false;
            if (tooDeep || coverage.shadow_roots >= maxShadows) {
              state.truncated = true;
            } else if (boundaryAllowed(node)) {
              coverage.shadow_roots++;
              yield* walk(state, { tree: node.shadowRoot, parent: scope, host: node,
                                   frameDepth, shadowDepth: shadowDepth + 1, depth: depth + 1 });
              // Assigned nodes remain in the light DOM for hit-testing,
              // labels and activeElement. Never allocate slot.assignedNodes().
              for (let source = node.firstChild; source; source = source.nextSibling) {
                const slot = source.assignedSlot;
                if (!slot || slot.getRootNode() !== node.shadowRoot || !boundaryAllowed(slot)) {
                  yield null;
                  continue;
                }
                const slots = [...(scope.slots || []), { source, slot }];
                yield* walk(state, { ...scope, slots, depth: depth + 1 }, source);
              }
            }
          } else if (!selected) {
            const isRoot = node === node.ownerDocument.documentElement;
            const info = (isRoot || node.matches(control)) && describe(node);
            if (info) {
              // A covered drop zone can still be a regular control. Keep
              // its pointer ref for auto-wait, without granting file access.
              let dropTarget;
              if (info.actions.includes("drop_files")) {
                dropTarget = fileTarget(scope, hit(node, scope));
                if (!dropTarget) info.actions = info.actions.filter(action => action !== "drop_files");
              }
              if (!info.actions.includes("upload") || hit(node, scope, true))
                yield { el: node, scope, info, dropTarget };
              if (!isRoot && (!node.matches(dropZone) || info.actions.includes("click"))) descend = false;
            }
            if (node.isContentEditable || node.matches("input,textarea,select")) descend = false;
          }
        }
      } else if (node.nodeType === Node.TEXT_NODE) {
        const parent = node.parentElement || tree.host;
        if (parent && visible(parent)) yield* textItems(node, state.needle);
      }
      node = next(node, boundary, descend);
    }
  }

  function validScope(scope, target) {
    try {
      for (let at = scope; at; at = at.parent) {
        const { host, parent, tree } = at;
        for (const {source, slot} of at.slots || []) {
          if (!source.isConnected || source.getRootNode() !== tree || source.assignedSlot !== slot ||
              source.parentElement?.shadowRoot !== slot.getRootNode() || !boundaryAllowed(slot) ||
              (target && !source.contains(target))) return false;
        }
        if (host) {
          if (!host.isConnected || host.getRootNode() !== parent.tree || !boundaryAllowed(host))
            return false;
          if (at.sameDocument ? host.contentDocument !== tree : host.shadowRoot !== tree) return false;
        }
        if (at.sameDocument && !at.sameDocument()) return false;
        target = host;
      }
      return true;
    } catch {
      return false;
    }
  }
  function attached({ el, scope, parent }) {
    return validScope(scope, el) && el.isConnected && el.parentNode === parent &&
      el.getRootNode() === scope.tree;
  }
  function current(el, record) {
    if (!attached(record)) return false;
    const info = describe(el, record.info.actions.includes("drop_files"));
    return info && fingerprint(el, info) === record.fingerprint;
  }
  // The same hit point can lie on a resizing element. Check the full box
  // and projected point, including for descendants of same-origin frames.
  function geometry(el, point) {
    const { left, top, width, height } = el.getBoundingClientRect();
    return { point, rect: [left, top, width, height] };
  }
  function probe(records, ref, action, destination) {
    const targets = [records.get(ref)];
    if (action === "drag") targets.push(records.get(destination));
    if (targets.some(r => !r || !attached(r))) return "stale";
    if (action === "drag" && (targets[0].el === targets[1].el ||
        targets[0].el.ownerDocument !== targets[1].el.ownerDocument)) return "unsupported";
    const capability = ["click", "type", "press_key", "drop_files"].includes(action) ? action : "pointer";
    for (const record of targets) {
      const { el, scope } = record;
      if (!record.info.actions.includes(capability) ||
          (el === el.ownerDocument.documentElement && action !== "scroll")) return "unsupported";
      if (protectedField(el)) return "stale";
      if (blocked(el) ||
          (action === "type" && (el.readOnly || el.closest("[aria-readonly=true]")))) return "blocked";
      if (!current(el, record)) return "stale";
      const point = hit(el, scope);
      if (!point) return "covered";
      if (action === "drop_files" && fileTarget(scope, point) !== record.dropTarget) return "stale";
      record.sample = geometry(el, point);
    }
    return targets.map(r => r.sample);
  }
  // Recheck just before acquiring a node for focus or dispatching the
  // initial pointer movement. A move after the final probe fails closed.
  function checkedHit(record, consume = true) {
    const point = hit(record.el, record.scope);
    if (!point) return "covered";
    if (record.sample) {
      const { rect, point: old } = record.sample;
      const now = geometry(record.el, point);
      if (point.x !== old.x || point.y !== old.y ||
          !rect.every((v, i) => v === now.rect[i])) return "unstable";
      if (consume) record.sample = null;
    }
    return point;
  }
  function focused(el, scope) {
    for (let at = scope; at; at = at.parent) {
      if (at.tree.activeElement !== el) return false;
      el = at.host;
    }
    return true;
  }
  function hit(el, scope, upload = false) {
    const view = el.ownerDocument.defaultView;
    const rect = el.getBoundingClientRect();
    let x = (Math.max(0, rect.left) + Math.min(view.innerWidth, rect.right)) / 2;
    let y = (Math.max(0, rect.top) + Math.min(view.innerHeight, rect.bottom)) / 2;
    let target = scope.tree.elementFromPoint(x, y);
    // Only the exact file input can bypass the protected-field guard, never
    // an associated label, an ancestor control or a document scroll.
    if (!target || !el.contains(target) || target.matches("iframe,object,embed") ||
        (upload ? target !== el : protectedField(target)))
      return null;
    if (el !== el.ownerDocument.documentElement) {
      // A nested interactive child is a distinct target.
      for (let n = target; n && n !== el; n = n.parentElement) {
        if (protectedField(n) || n.shadowRoot || (n.matches(control) && describe(n))) return null;
      }
    } else {
      for (let n = 0; target.shadowRoot; n++) {
        if (n >= maxBoundaries) return null;
        target = target.shadowRoot.elementFromPoint(x, y);
        if (!target || protectedField(target) || target.matches("iframe,object,embed")) return null;
      }
    }
    return project(scope, x, y);
  }
  // Hit-testing only inside the child misses parent overlays. Shadow roots
  // share their document's coordinates; only document boundaries add offsets.
  function project(scope, x, y, check = true) {
    for (let at = scope; at.parent; at = at.parent) {
      if (at.sameDocument) {
        const origin = frameOrigin(at.host, at.tree);
        if (!origin) return null;
        x += origin.x;
        y += origin.y;
      }
      if (check && at.parent.tree.elementFromPoint(x, y) !== at.host) return null;
    }
    return { x, y };
  }
  function currentFrame(record) {
    if (!record || record.info.role !== "iframe" || !attached(record)) return false;
    const now = foreignFrame(record.el, record.scope);
    return now && now.src === record.src && now.info.name === record.info.name &&
      now.top.x === record.top.x && now.top.y === record.top.y &&
      ["x", "y", "width", "height"].every(k => now.box[k] === record.box[k]);
  }
  function frame(record, x, y) {
    if (!currentFrame(record)) return "stale";
    const { el, scope, box } = record;
    if (x === null && y === null) return el;
    if (!Number.isFinite(x) || !Number.isFinite(y) || x < 0 || x >= box.width ||
        y < 0 || y >= box.height) return "covered";
    x += box.x;
    y += box.y;
    if (scope.tree.elementFromPoint(x, y) !== el) return "covered";
    return project(scope, x, y) || "covered";
  }
  function keyTarget(record, focus) {
    if (!record || !current(record.el, record)) return "stale";
    const { el, scope, info } = record;
    if (!info.actions.includes("press_key") || protectedField(el) ||
        el === el.ownerDocument.documentElement) return "unsupported";
    const point = checkedHit(record);
    if (typeof point === "string") return point;
    if (focus) return el;
    return focused(el, scope) ? "ready" : "unfocused";
  }
  function resolve(records, ref, action, phase, replace) {
    const record = records.get(ref);
    if (!record || !current(record.el, record)) return "stale";
    const { el, scope } = record;
    const capability = action === "click" || action === "type" ? action : "pointer";
    if (!record.info.actions.includes(capability) ||
        (el === el.ownerDocument.documentElement && action !== "scroll")) return "unsupported";
    // Cross-origin input checks its parent hit point before acquiring focus.
    const point = checkedHit(record, phase !== "point" || (action !== "key" && action !== "type"));
    if (typeof point === "string") return point;
    if (phase === "point") return point;
    if (phase === "focus") return el;
    if (!focused(el, scope)) return "unfocused";
    if (replace) {
      if (el.isContentEditable) {
        const selection = el.ownerDocument.getSelection();
        const range = el.ownerDocument.createRange();
        range.selectNodeContents(el);
        selection.removeAllRanges();
        selection.addRange(range);
      } else {
        el.select();
      }
    }
    return current(el, record) && focused(el, scope) ? "ready" : "stale";
  }
  // Read both ends in one renderer task. An earlier snapshot, another frame,
  // a document-scroll reference or two references to one node cannot drag.
  function drag(records, source, destination) {
    const a = records.get(source), b = records.get(destination);
    if (!a || !b || !current(a.el, a) || !current(b.el, b)) return "stale";
    if (a.el === b.el || a.el.ownerDocument !== b.el.ownerDocument ||
        [a, b].some(r => r.el === r.el.ownerDocument.documentElement ||
          !r.info.actions.includes("pointer"))) return "unsupported";
    const from = checkedHit(a), to = checkedHit(b);
    if (typeof from === "string") return from;
    if (typeof to === "string") return to;
    if (Math.hypot(from.x - to.x, from.y - to.y) < 5) return "unsupported";
    return { from, to };
  }
  // File drops are limited to the top document. A change of the child
  // under the hit point can redirect the drop without moving its container.
  function fileTarget(scope, point) {
    const node = point && scope.tree.elementFromPoint(point.x, point.y);
    return node && boundaryAllowed(node) ? node : null;
  }
  // Chromium dispatches by viewport point. Keep the full stability sample
  // until drop and require the page to opt in by canceling a trusted dragover.
  function dropPoint(records, ref, phase) {
    const record = records.get(ref);
    if (!record || !current(record.el, record)) return "stale";
    const { el, info } = record;
    if (el.ownerDocument !== doc || !info.actions.includes("drop_files")) return "unsupported";
    const point = checkedHit(record, false);
    if (typeof point === "string") return point;
    if (fileTarget(record.scope, point) !== record.dropTarget) return "stale";
    if (phase === "dragOver") {
      window.addEventListener("dragover", event => {
        const path = event.composedPath();
        if (event.isTrusted && path[0] === record.dropTarget && path.includes(el) &&
            event.dataTransfer?.types.includes("Files")) record.dragOver = event;
      }, { capture: true, once: true, signal: AbortSignal.timeout(2000) });
    }
    if (phase === "drop" && (!record.dragOver?.defaultPrevented ||
        record.dragOver.dataTransfer.dropEffect !== "copy")) return "unsupported";
    return point;
  }
  function transfer(records, ref, action, count) {
    const record = records.get(ref);
    if (!record || record.claimed || !current(record.el, record)) return "stale";
    const { el, info, scope } = record;
    const upload = action === "upload";
    if ((!upload && action !== "download") || !info.actions.includes(action) ||
        (upload && (!Number.isSafeInteger(count) || count < 1 || (count > 1 && !el.multiple))))
      return "unsupported";
    if (!hit(el, scope, upload)) return "covered";
    record.claimed = true;
    // Return the node by debugger handle only. Paths never enter this world.
    return upload ? el : { url: el.href };
  }
  function currentSection(record) {
    if (!record || record.info.role === "iframe" || !attached(record)) return false;
    const now = section(record.el, record.scope);
    return now && now.id === record.id && now.info.role === record.info.role &&
      now.info.name === record.info.name;
  }

  // At most one active observer in this isolated world. It watches only the
  // bounded set of trees visited so far and disconnects on the first mutation,
  // a fresh snapshot, or consumption of the cursor. No mutation history is kept.
  const cursorKey = Symbol.for("alice.page.cursor");
  function observe(trees) {
    let dirty = false;
    const stop = () => {
      dirty = true;
      observer.disconnect();
    };
    const observer = new MutationObserver(stop);
    for (const root of trees) {
      observer.observe(root, { subtree: true, childList: true, attributes: true, characterData: true });
    }
    function valid() {
      if (observer.takeRecords().length) stop();
      return !dirty;
    }
    return { stop, valid };
  }
  function scan(token, query, limit, selected = null) {
    const scope = selected ? selected.scope : documentScope(doc);
    const state = {
      selected, needle: (query || "").toLowerCase(), trees: new Set(), documents: [], truncated: false,
      coverage: { frames: 0, shadow_roots: 0, skipped_frames: 0 }
    };
    for (let at = scope; at; at = at.parent) state.trees.add(at.tree);
    state.stream = walk(state, scope, selected?.el);
    state.item = state.stream.next();
    return page(state, token, query, limit);
  }
  function page(state, token, query, limit) {
    const records = new Map(), contents = new Map();
    const data = {
      title: documentTitle(doc), outline: "", refs: [], content_refs: [],
      truncated: false, continuation: null
    };
    const { needle } = state;
    function add(item) {
      if (!item) return true;
      const info = item.info || item.content?.info;
      let line = info ? (info.role + " " + info.name).trim() : item.text;
      if (info && !line.toLowerCase().includes(needle)) return true;
      if (item.content) {
        if (contents.size === maxContents) return false;
        const ref = token + ":s" + (contents.size + 1);
        const { frameDepth, shadowDepth } = item.content.scope;
        contents.set(ref, item.content);
        data.content_refs.push({ ref, ...info, frame_depth: frameDepth, shadow_depth: shadowDepth });
        return true;
      }
      const ref = token + ":" + (records.size + 1);
      if (item.info) {
        if (records.size === limit) return false;
        line = "[" + ref + "] " + line;
      }
      const separator = data.outline && !item.continued ? "\n" : "";
      if (data.outline.length + separator.length + line.length > maxOutline) return false;
      data.outline += separator + line;
      if (item.info) {
        const { el, scope, dropTarget } = item;
        records.set(ref, { el, parent: el.parentNode, scope, info, dropTarget, fingerprint: fingerprint(el, info) });
        data.refs.push({ ref, ...info, frame_depth: scope.frameDepth, shadow_depth: scope.shadowDepth });
      }
      return true;
    }
    for (let n = 0; n < maxNodes && !state.item.done && add(state.item.value); n++)
      state.item = state.stream.next();
    data.coverage = { ...state.coverage };
    data.truncated = state.truncated || !state.item.done;
    if (!state.item.done) data.continuation = "p" + token;
    const watch = window[cursorKey] = data.continuation ? observe(state.trees) : null;
    let used = false;
    function valid() {
      return !used && (!state.selected || currentSection(state.selected)) &&
        state.documents.every(scope => validScope(scope));
    }
    function rescan(nextToken, nextQuery, nextLimit, scopeRef, continuation) {
      if (!valid() || !nextToken || nextToken === token || !Number.isInteger(nextLimit) ||
          nextLimit < 1 || nextLimit > 256 || (scopeRef == null) === (continuation == null))
        return null;
      const selected = contents.get(scopeRef);
      if (continuation != null) {
        if (!watch || continuation !== data.continuation || nextQuery !== query ||
            nextLimit !== limit || !watch.valid()) return null;
      } else if (!currentSection(selected)) {
        return null;
      }
      used = true;
      records.clear();
      contents.clear();
      watch?.stop();
      return selected ? scan(nextToken, nextQuery, nextLimit, selected) :
        page(state, nextToken, nextQuery, nextLimit);
    }
    // rawKeyDown and char are separate CDP events. A page can cancel the
    // down event or move focus before Chromium inserts its character.
    let pendingKey = null;
    function keyPhase(ref, start, typing) {
      const record = records.get(ref);
      const pending = pendingKey;
      pendingKey = null;
      if (pending) pending.view.removeEventListener("keydown", pending.listener, true);
      if (!record || !current(record.el, record)) return "stale";
      const { el, info, scope } = record;
      if (!info.actions.includes(typing ? "type" : "press_key") || !focused(el, scope))
        return "unfocused";
      if (!hit(el, scope)) return "covered";
      if (!start) {
        if (!pending?.event || pending.ref !== ref) return "stale";
        return { canceled: pending.event.defaultPrevented };
      }
      const view = el.ownerDocument.defaultView;
      const state = { ref, view, listener: null, event: null };
      state.listener = e => {
        if (e.isTrusted && e.composedPath().includes(el)) state.event = e;
      };
      view.addEventListener("keydown", state.listener, { capture: true, once: true });
      pendingKey = state;
      return "ready";
    }
    return {
      get data() { return valid() ? data : null; },
      keyPhase,
      probe: (...args) => probe(records, ...args),
      resolve: (...args) => resolve(records, ...args),
      drag: (...args) => drag(records, ...args),
      dropPoint: (...args) => dropPoint(records, ...args),
      transfer: (...args) => transfer(records, ...args),
      keyTarget: (ref, focus) => keyTarget(records.get(ref), focus),
      frame: (ref, x, y) => frame(contents.get(ref), x, y),
      frameFocused(ref) {
        const record = contents.get(ref);
        return currentFrame(record) && focused(record.el, record.scope) ? "ready" : "stale";
      },
      rescan
    };
  }
  window[cursorKey]?.stop();
  return scan(token, query, limit);
}
