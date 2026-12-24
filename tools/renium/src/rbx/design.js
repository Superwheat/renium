// Runs in a design's page and tells the page around it, in base64, the batch
// ops that build the same picture from Roblox UI, or for `ASKED.picture` where
// in the window the design is. `ASKED.fonts` has Roblox's families by the names
// pages use, `ASKED.name` and `ASKED.parent` are the ScreenGui's own.
const FONTS = ASKED.fonts;
// The parts between the commas that stand in no brackets.
const list = text => {
  let depth = 0;
  return [...text].reduce((parts, char) => {
    depth += (char === "(") - (char === ")");
    char === "," && !depth ? parts.push("") : parts[parts.length - 1] += char;
    return parts;
  }, [""]).map(part => part.trim());
};
const families = style => list(style.fontFamily).map(name => name.replace(/^["']|["']$/g, ""));
const known = name => FONTS[name.toLowerCase()];
const foreign = new Set();
// Before the page is laid out for good every text gets a font Roblox has.
addEventListener("DOMContentLoaded", () => {
  for (const element of [document.body, ...document.body.querySelectorAll("*")]) {
    const asked = families(getComputedStyle(element));
    const font = asked.map(known).find(Boolean) ?? FONTS.arimo;
    const writes = [...element.childNodes].some(kid => kid.nodeType === 3 && kid.data.trim());
    if (writes && known(asked[0]) !== font) foreign.add(`${asked[0]} is not a font of Roblox, ${font.name} stands in`);
    element.renium = font;
  }
  for (const element of [document.body, ...document.body.querySelectorAll("*")]) {
    element.style.setProperty("font-family", `"${element.renium.name}"`, "important");
  }
});
const build = page => {
  const ops = [], notes = new Map(), names = new Map(), lacks = new Map();
  const note = (text, op) => notes.set(text, [...(notes.get(text) ?? []), op]);
  const near = value => Math.round(value * 1e5) / 1e5;
  const px = text => parseFloat(text) || 0;
  const all = [document.body, ...document.body.querySelectorAll("*")];

  const real = [];
  for (const element of all) {
    for (const side of ["before", "after"]) {
      const style = getComputedStyle(element, "::" + side);
      if (/^(none|normal)$/.test(style.content) || style.display === "none") continue;
      const copy = document.createElement("renium-" + side);
      for (const name of style) copy.style.setProperty(name, style.getPropertyValue(name));
      copy.textContent = style.content.replace(/^"|"$/g, "");
      real.push([element, side, copy]);
    }
  }
  const own = document.head.appendChild(document.createElement("style"));
  // `blank` comes first in both lists a sign is measured with, so that the
  // system takes the same font for a sign that is in neither.
  own.textContent = `[data-renium]::before, [data-renium]::after { content: none !important }
    @font-face { font-family: blank; src: local("Arial"), local("Liberation Sans"), local("DejaVu Sans"); unicode-range: U+20 }`;
  for (const [element, side, copy] of real) {
    element.dataset.renium = "";
    side === "before" ? element.prepend(copy) : element.append(copy);
    all.push(copy);
  }
  const turns = new Map();
  for (const element of all) {
    const style = getComputedStyle(element), at = new DOMMatrix(style.transform);
    const turn = Math.atan2(at.b, at.a) * 180 / Math.PI + px(style.rotate);
    if (Math.abs(turn) < 0.1) continue;
    const wide = Math.hypot(at.a, at.b);
    element.style.transform = `matrix(${wide}, 0, 0, ${(at.a * at.d - at.b * at.c) / wide}, ${at.e}, ${at.f})`;
    element.style.rotate = "none";
    turns.set(element, near(turn));
  }

  const paint = document.createElement("canvas").getContext("2d", { willReadFrequently: true });
  const color = text => {
    const parts = /^rgba?\(/.test(text) && text.match(/[\d.]+/g).map(Number);
    if (parts) return { rgb: parts.slice(0, 3).map(Math.round), a: parts[3] ?? 1 };
    paint.clearRect(0, 0, 1, 1);
    paint.fillStyle = text;
    paint.fillRect(0, 0, 1, 1);
    const [r, g, b, a] = paint.getImageData(0, 0, 1, 1).data;
    return { rgb: [r, g, b], a: a / 255 };
  };
  // A CSS angle counts from upward, a UIGradient's from the right.
  const gradient = (text, box) => {
    const parts = list(text.slice(text.indexOf("(") + 1, -1));
    let angle = 180;
    if (/^(to |-?[\d.]+(deg|turn|rad))/.test(parts[0])) {
      const [first] = parts.splice(0, 1);
      const [x, y] = [/right/.test(first) - /left/.test(first), /bottom/.test(first) - /top/.test(first)];
      angle = first.startsWith("to ")
        ? Math.atan2(x * (y ? box.h : 1), -y * (x ? box.w : 1)) * 180 / Math.PI
        : px(first) * (first.endsWith("turn") ? 360 : first.endsWith("rad") ? 180 / Math.PI : 1);
    }
    const turn = angle * Math.PI / 180;
    const length = Math.abs(box.w * Math.sin(turn)) + Math.abs(box.h * Math.cos(turn));
    const stops = parts.map(part => {
      const at = part.match(/\s(-?[\d.]+)(%|px)$/);
      return { ...color(at ? part.slice(0, at.index) : part), at: at && at[1] / (at[2] === "%" ? 100 : length) };
    });
    stops[0].at ??= 0;
    stops.at(-1).at ??= 1;
    stops.forEach((stop, index) => {
      if (stop.at !== null) return;
      const next = stops.findIndex((other, after) => after > index && other.at !== null);
      const last = stops[index - 1].at;
      stop.at = last + (stops[next].at - last) / (next - index + 1);
    });
    const keys = stops.map(stop => ({ ...stop, at: near(Math.min(Math.max(stop.at, 0), 1)) }))
      .filter((stop, index, kept) => !index || stop.at > kept[index - 1].at);
    if (keys[0].at > 0) keys.unshift({ ...keys[0], at: 0 });
    if (keys.at(-1).at < 1) keys.push({ ...keys.at(-1), at: 1 });
    const props = {
      Color: `ColorSequence.new({${keys.map(({ at, rgb }) => `ColorSequenceKeypoint.new(${at}, Color3.fromRGB(${rgb}))`)}})`,
      Rotation: near(angle - 90),
    };
    if (keys.some(({ a }) => a < 1)) {
      props.Transparency = `NumberSequence.new({${keys.map(({ at, a }) => `NumberSequenceKeypoint.new(${at}, ${near(1 - a)})`)}})`;
    }
    return props;
  };

  // In Luau `Card.Name` is the property, not a child of that name.
  const taken = /^(Name|ClassName|Parent|Size|Position|Rotation|Visible|Active|Style|Text|Font|Image|Selected|Selectable|Modal|Transparency|ZIndex)$/;
  const add = (at, name, type, props) => {
    if (taken.test(name)) name += type === "TextLabel" ? "Label" : "Frame";
    const op = { op: "add", parent: at, name, class: type, ref: "n" + ops.length, props };
    ops.push(op);
    const key = at + "/" + name;
    names.set(key, [...(names.get(key) ?? []), op]);
    return op;
  };
  const inside = op => "#" + op.ref;
  const place = (box, base) => ({
    Position: [near((box.x - base.x) / base.w), 0, near((box.y - base.y) / base.h), 0],
    Size: [near(box.w / base.w), 0, near(box.h / base.h), 0],
  });
  const layer = style => {
    const placed = style.position !== "static";
    return style.zIndex === "auto" ? 1 + placed : +style.zIndex + (style.zIndex >= 0 ? 2 : 0);
  };
  const title = text => text.replace(/(^|[^a-z0-9]+)([a-z0-9])/gi, (_, __, first) => first.toUpperCase());

  const shadow = text => {
    const tint = text.match(/^[a-z]+\([^)]*\)|#\w+/i)[0];
    const [x, y, blur, spread = 0] = text.replace(tint, "").match(/-?[\d.]+px/g).map(px);
    return { paint: color(tint), x, y, blur, spread, inset: /inset/.test(text) };
  };
  const stroke = (op, { rgb, a }, share, alpha) => add(inside(op), "UIStroke", "UIStroke", {
    Color: rgb, Transparency: near(1 - a * alpha), Thickness: near(share), StrokeSizingMode: "ScaledSize",
  });
  const shadows = (op, cast, box, alpha, props) => {
    for (const { paint, x, y, blur, spread, inset } of cast) {
      add(inside(op), "Shadow", "UIShadow", {
        Color: paint.rgb,
        Transparency: near(1 - paint.a * alpha),
        Offset: [near(x / box.w), 0, near(y / box.h), 0],
        BlurRadius: [near(blur / Math.min(box.w, box.h)), 0],
        ...(spread && { Spread: [near(spread / box.w), 0, near(spread / box.h), 0] }),
        ...(inset && { Inset: true }),
        ...props,
      });
    }
  };

  const face = style => {
    const font = known(families(style)[0]);
    const weight = font.weights.reduce((best, has) => Math.abs(has - style.fontWeight) < Math.abs(best - style.fontWeight) ? has : best);
    const named = ["Thin", "ExtraLight", "Light", "Regular", "Medium", "SemiBold", "Bold", "ExtraBold", "Heavy"][weight / 100 - 1];
    return `Font.new("${font.family}", Enum.FontWeight.${named}, Enum.FontStyle.${style.fontStyle === "italic" ? "Italic" : "Normal"})`;
  };
  const measure = (char, families) => {
    paint.font = `100px ${families}`;
    const { width, actualBoundingBoxAscent, actualBoundingBoxRight } = paint.measureText(char);
    return [width, actualBoundingBoxAscent, actualBoundingBoxRight].join();
  };

  // The lines as the page broke them, each as high as the font, which is
  // what TextSize counts.
  const label = (node, element, style, at, base, alpha, name) => {
    const range = document.createRange(), lines = [];
    let offset = 0;
    for (const char of node.data) {
      range.setStart(node, offset);
      range.setEnd(node, offset += char.length);
      const box = [...range.getClientRects()].find(({ width }) => width > 0);
      if (!box) continue;
      let line = lines.at(-1);
      if (!line || box.top - line.y > line.h / 2) {
        line = { x: box.left, y: box.top, h: box.height, right: box.right, text: "" };
        lines.push(line);
      }
      line.text += /\s/.test(char) ? " " : char;
      line.right = Math.max(line.right, box.right);
    }
    const cased = { uppercase: text => text.toUpperCase(), lowercase: text => text.toLowerCase(), capitalize: text => text.replace(/(^|\s)\S/g, first => first.toUpperCase()) };
    const text = lines.map(line => line.text.trim()).join("\n");
    if (!text.trim()) return;
    const x = Math.min(...lines.map(line => line.x)), right = Math.max(...lines.map(line => line.right));
    const pitch = lines.length > 1 ? (lines.at(-1).y - lines[0].y) / (lines.length - 1) : 0;
    const { y, h } = lines[0], box = { x, y, w: right - x, h: h + pitch * (lines.length - 1) };
    // Roblox's letters may run a little wider than the page's.
    const room = box.w * 0.05 + 4;
    // A scaled text takes the whole size below; this makes it the nearest.
    box.y -= 0.25;
    box.h += 0.5;
    const outer = element.getBoundingClientRect(), edge = side => px(style[`border${side}Width`]) + px(style[`padding${side}`]);
    const left = outer.left + edge("Left"), end = outer.right - edge("Right");
    const alone = style.display !== "inline" && !element.children.length;
    let side = /center/.test(style.textAlign) ? "Center" : /right|end/.test(style.textAlign) ? "Right" : "Left";
    if (alone && side === "Left" && x - left > 1) side = Math.abs(x - left - end + right) < 2 ? "Center" : end - right < 1 ? "Right" : side;
    box.x -= side === "Center" ? room / 2 : side === "Right" ? room : 0;
    box.w += room;
    // The only text of a box has all of its width: a script may set a longer one.
    if (alone) {
      const to = Math.max(box.x + box.w, end);
      if (side !== "Left") box.x = Math.min(box.x, left);
      box.w = to - box.x;
    }
    const cut = style.webkitBackgroundClip === "text" && /^linear/.test(style.backgroundImage);
    const ink = color(cut ? "#fff" : style.webkitTextFillColor), font = known(families(style)[0]);
    const op = add(at, name, "TextLabel", {
      ...place(box, base),
      BackgroundTransparency: 1,
      BorderSizePixel: 0,
      Text: (cased[style.textTransform] ?? (same => same))(text),
      FontFace: face(style),
      TextSize: Math.round(h),
      TextScaled: true,
      TextColor3: ink.rgb,
      TextTransparency: near(1 - ink.a * alpha),
      TextXAlignment: side,
      ZIndex: layer(style),
      ...(pitch > h && { LineHeight: near(Math.min(pitch / h, 3)) }),
    });
    if (cut) add(inside(op), "UIGradient", "UIGradient", gradient(list(style.backgroundImage)[0], box));
    const thick = px(style.webkitTextStrokeWidth), line = color(style.webkitTextStrokeColor);
    if (thick && line.a) stroke(op, line, thick / 2 / h, alpha);
    const cast = style.textShadow === "none" ? [] : list(style.textShadow).map(shadow);
    // Hard shadows to all sides are how pages outline letters.
    const around = cast.filter(({ x, y, blur }) => !blur && cast.some(other => !other.blur && other.x === -x && other.y === -y));
    const outlined = around.length > 3 && !thick;
    if (outlined) stroke(op, around[0].paint, Math.max(...around.map(({ x, y }) => Math.max(Math.abs(x), Math.abs(y)))) / h, alpha);
    shadows(op, cast.filter(part => !outlined || !around.includes(part)), box, alpha, { Mode: "Text" });
    const lost = [...new Set(text)].filter(char => char > "\u024f" && measure(char, `blank, "${font.name}"`) === measure(char, "blank"));
    for (const char of lost) lacks.set(font.name, (lacks.get(font.name) ?? new Set()).add(char));
    if (px(style.letterSpacing)) note("Roblox has no letter spacing", op);
  };

  const visit = (element, at, base, alpha, pressed) => {
    const style = getComputedStyle(element), type = element.tagName.toLowerCase();
    if (/^(script|style|template|noscript|link|meta|title)$/.test(type)) return;
    alpha *= +style.opacity;
    const { left: x, top: y, width: w, height: h } = element.getBoundingClientRect(), box = { x, y, w, h };
    if (style.display === "none" || !alpha) {
      if (element.id || element.className) note("hidden in the design and left out", { name: title(element.id || element.classList[0]) });
      return;
    }
    const kids = [...element.childNodes].filter(kid => kid.nodeType === 1 || kid.nodeType === 3 && kid.data.trim());
    const name = title(element.id || (typeof element.className === "string" && element.classList[0]) || { a: "Link", p: "Text", h1: "Title", h2: "Title", h3: "Title", img: "Icon", ul: "List", li: "Item" }[type] || type.replace("renium-", ""));
    const layers = style.backgroundImage === "none" || style.webkitBackgroundClip === "text" ? [] : list(style.backgroundImage);
    const back = style.webkitBackgroundClip === "text" ? { a: 0 } : color(style.backgroundColor);
    const slope = layers.find(part => /^linear/.test(part));
    const other = layers.find(part => /^(repeating|radial|conic)/.test(part));
    const picture = type === "img" ? element.getAttribute("src") : layers.find(part => /^url/.test(part))?.slice(5, -2);
    const sides = ["Top", "Right", "Bottom", "Left"].map(side => ({ wide: px(style[`border${side}Width`]), ...color(style[`border${side}Color`]) }));
    const even = sides.every(({ wide, rgb }) => wide === sides[0].wide && rgb.join() === sides[0].rgb.join());
    const framed = sides.some(({ wide, a }) => wide && a);
    const drawn = back.a > 0 || slope || other || picture != null || framed || style.boxShadow !== "none";
    const button = /^(button|summary)$/.test(type) || type === "a" || element.getAttribute("role") === "button" || element.hasAttribute("onclick") || style.cursor === "pointer" && !pressed;
    const field = /^(input|textarea)$/.test(type);
    const scrolls = /auto|scroll/.test(style.overflow) && (element.scrollHeight > element.clientHeight + 1 || element.scrollWidth > element.clientWidth + 1);
    const plain = !drawn && !button && !field && !scrolls && !turns.has(element);
    const unseen = style.visibility === "hidden";
    if (plain && kids.length === 1 && kids[0].nodeType === 3) {
      if (!unseen) label(kids[0], element, style, at, base, alpha, name);
      return;
    }
    const small = Math.min(w, h);
    const radius = ["TopLeft", "TopRight", "BottomRight", "BottomLeft"].map(corner => {
      const given = style[`border${corner}Radius`];
      return near(Math.min(px(given) / (given.includes("%") ? 100 : small || 1), 0.5));
    });
    const out = kid => {
      const inner = kid.getBoundingClientRect?.();
      return inner && (inner.left < x - 1 || inner.top < y - 1 || inner.right > x + w + 1 || inner.bottom > y + h + 1);
    };
    const cutsCorner = kid => {
      const inner = kid.getBoundingClientRect?.();
      return inner && inner.left < x + small * 0.1 && inner.right > x + small * 0.1 && px(getComputedStyle(kid).borderTopLeftRadius) < radius[0] * small * 0.5;
    };
    const clips = style.overflow !== "visible" && !scrolls && [...element.querySelectorAll("*")].some(kid => out(kid) || radius[0] && cutsCorner(kid));
    let holder = at, ground = base;
    if (small > 0 && !(plain && !clips && !element.id && !element.className)) {
      const kind = field ? "TextBox" : picture != null ? (button ? "ImageButton" : "ImageLabel") : button ? "TextButton" : clips && radius[0] ? "CanvasGroup" : scrolls && !drawn ? "ScrollingFrame" : "Frame";
      const shown = unseen ? 0 : alpha;
      const op = add(at, name, kind, {
        ...place(box, base),
        BorderSizePixel: 0,
        ...((slope || back.a > 0) && { BackgroundColor3: slope ? [255, 255, 255] : back.rgb }),
        BackgroundTransparency: slope ? near(1 - shown) : near(1 - back.a * shown),
        ZIndex: layer(style),
        ...(clips && kind !== "CanvasGroup" && { ClipsDescendants: true }),
        ...(turns.has(element) && { Rotation: turns.get(element) }),
        ...(kind === "TextButton" && { Text: "" }),
      });
      holder = inside(op);
      ground = box;
      if (picture != null) {
        const asset = picture.match(/^(?:rbxassetid:\/\/)?(\d+)$/);
        op.props.Image = asset ? "rbxassetid://" + asset[1] : "";
        op.props.ScaleType = { contain: "Fit", cover: "Crop" }[type === "img" ? style.objectFit : style.backgroundSize] ?? "Stretch";
        if (!asset) note(`shows ${picture.startsWith("data:") ? "a picture" : picture}: upload it (\`rbx iu\`) and set its Image`, op);
      }
      if (field) {
        const high = type === "input" ? (h - px(style.fontSize) * 1.2) / 2 : px(style.paddingTop), size = Math.round(px(style.fontSize) * 1.2);
        Object.assign(op.props, { Text: element.value, PlaceholderText: element.placeholder, TextColor3: color(style.color).rgb, PlaceholderColor3: color(getComputedStyle(element, "::placeholder").color).rgb, TextSize: size, TextScaled: type === "input", TextXAlignment: "Left", TextYAlignment: type === "input" ? "Center" : "Top", FontFace: face(style), ClearTextOnFocus: false });
        add(holder, "UIPadding", "UIPadding", { PaddingLeft: [near(px(style.paddingLeft) / w), 0], PaddingRight: [near(px(style.paddingRight) / w), 0], PaddingTop: [near(high / h), 0], PaddingBottom: [near(high / h), 0] });
      }
      if (radius.some(Boolean)) {
        const [TopLeftRadius, TopRightRadius, BottomRightRadius, BottomLeftRadius] = radius.map(share => [share, 0]);
        const same = radius.every(share => share === radius[0]);
        add(holder, "UICorner", "UICorner", same ? { CornerRadius: TopLeftRadius } : { TopLeftRadius, TopRightRadius, BottomRightRadius, BottomLeftRadius });
      }
      if (slope) add(holder, "UIGradient", "UIGradient", gradient(slope, box));
      if (other) note("a round or repeating gradient has no Roblox form", op);
      if (framed && even) {
        const [{ wide, rgb, a }] = sides;
        add(holder, "UIStroke", "UIStroke", { ApplyStrokeMode: "Border", BorderStrokePosition: "Inner", StrokeSizingMode: "ScaledSize", Thickness: near(wide / small), Color: rgb, Transparency: near(1 - a * shown) });
      } else if (framed) {
        const edges = [{ x, y, w, h: sides[0].wide }, { x: x + w - sides[1].wide, y, w: sides[1].wide, h }, { x, y: y + h - sides[2].wide, w, h: sides[2].wide }, { x, y, w: sides[3].wide, h }];
        edges.forEach((edge, index) => sides[index].wide && add(holder, "Edge", "Frame", { ...place(edge, box), BorderSizePixel: 0, BackgroundColor3: sides[index].rgb, BackgroundTransparency: near(1 - sides[index].a * shown) }));
      }
      if (style.boxShadow !== "none") shadows(op, list(style.boxShadow).map(shadow), box, shown);
      if (type === "svg" || type === "canvas" || type === "video") note(`a drawing (${type}) has no Roblox form; upload a picture of it`, op);
      if (scrolls) {
        const list = drawn ? add(holder, "List", "ScrollingFrame", { Size: [1, 0, 1, 0], BackgroundTransparency: 1, BorderSizePixel: 0 }) : op;
        const canvas = { w: element.scrollWidth, h: element.scrollHeight };
        Object.assign(list.props, { CanvasSize: [canvas.w > element.clientWidth + 1 ? near(canvas.w / w) : 0, 0, near(canvas.h / h), 0], ScrollBarThickness: 6 });
        holder = inside(list);
        ground = { x: x - element.scrollLeft, y: y - element.scrollTop, w: Math.max(w, canvas.w), h: Math.max(h, canvas.h) };
      }
    }
    if (type === "svg" || field) return;
    for (const kid of kids) {
      if (kid.nodeType === 1) visit(kid, holder, ground, alpha, pressed || button);
      else if (!unseen) label(kid, element, style, holder, ground, alpha, holder === at ? name : "Label");
    }
  };

  add(ASKED.parent, ASKED.name, "ScreenGui", { IgnoreGuiInset: true, ResetOnSpawn: false, ZIndexBehavior: "Sibling" });
  const ground = [document.body, document.documentElement].map(element => getComputedStyle(element)).find(style => color(style.backgroundColor).a || style.backgroundImage !== "none");
  if (ground) {
    const back = add("#n0", "Back", "Frame", { Size: [1, 0, 1, 0], BorderSizePixel: 0, BackgroundColor3: color(ground.backgroundColor).rgb, BackgroundTransparency: near(1 - color(ground.backgroundColor).a), ZIndex: 0 });
    const slope = list(ground.backgroundImage).find(part => /^linear/.test(part));
    if (slope) {
      Object.assign(back.props, { BackgroundColor3: [255, 255, 255], BackgroundTransparency: 0 });
      add(inside(back), "UIGradient", "UIGradient", gradient(slope, page));
    }
    note("is the page's background and hides the game; remove it if the game should show", back);
  }
  const stage = add("#n0", "Stage", "Frame", { AnchorPoint: [0.5, 0.5], Position: [0.5, 0, 0.5, 0], Size: [1, 0, 1, 0], BackgroundTransparency: 1, BorderSizePixel: 0 });
  add(inside(stage), "UIAspectRatioConstraint", "UIAspectRatioConstraint", { AspectRatio: near(page.w / page.h) });
  const { style } = document.body;
  Object.assign(style, { background: "none", border: "none", boxShadow: "none" });
  for (const kid of document.body.childNodes) {
    if (kid.nodeType === 1) visit(kid, inside(stage), page, 1, false);
    else if (kid.nodeType === 3 && kid.data.trim()) label(kid, document.body, getComputedStyle(document.body), inside(stage), page, 1, "Label");
  }

  for (const same of names.values()) {
    if (same.length > 1) same.forEach((op, index) => op.name += index + 1);
  }
  const signs = [...lacks].map(([font, chars]) => `${font} has no ${[...chars].join(" ")}: Roblox shows another sign or none, so use a picture or a Path2D`);
  const told = [...foreign, ...signs, ...[...notes].map(([text, of]) => {
    const list = [...new Set(of.map(({ name }) => name))];
    return `${list.slice(0, 4).join(", ")}${list.length > 4 ? ` and ${list.length - 4} more` : ""}: ${text}`;
  })];
  return { ops, notes: told };
};
addEventListener("load", async () => {
  await document.fonts.ready;
  const { scrollWidth, scrollHeight } = document.documentElement;
  if (scrollWidth > innerWidth || scrollHeight > innerHeight) {
    const grown = new Promise(done => addEventListener("message", done, { once: true }));
    parent.postMessage({ grow: { width: scrollWidth + "px", height: scrollHeight + "px" } }, "*");
    await grown;
  }
  for (const moving of document.getAnimations()) {
    try { moving.finish(); } catch { moving.cancel(); }
  }
  const body = document.body.getBoundingClientRect(), fits = Math.abs(body.width - innerWidth) < 1;
  const page = fits ? { x: 0, y: 0, w: innerWidth, h: Math.max(innerHeight, document.documentElement.scrollHeight) } : { x: body.left, y: body.top, w: body.width, h: body.height };
  if (ASKED.picture) {
    const back = [document.body, document.documentElement].map(element => getComputedStyle(element).background).find(text => !/^rgba\(0, 0, 0, 0\) none/.test(text));
    return parent.postMessage({ ...page, back }, "*");
  }
  let told;
  try { told = build(page); } catch (problem) { told = { problem: String(problem.stack) }; }
  const bytes = new TextEncoder().encode(JSON.stringify(told));
  parent.postMessage(btoa(Array.from(bytes, byte => String.fromCharCode(byte)).join("")), "*");
});
