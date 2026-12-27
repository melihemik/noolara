// How system tests find their way around a page. All of it is sent along with each question, so it works
// on every page, and leaves nothing behind there.
(async (question, path, ...details) => {
  const LINKS = "a[href], area[href], [role=link]"
  const BUTTONS = "button, summary, [role=button], [role=tab], [role=menuitem]"
    + ", input:is([type=submit], [type=button], [type=reset], [type=image])"
  const CHOICES = "input:is([type=checkbox], [type=radio])"
  const FIELDS = "textarea, select, trix-editor, [contenteditable]:not(trix-editor, [contenteditable=false])"
    + ", input:not([type=submit], [type=button], [type=reset], [type=image], [type=hidden])"
  // They can't be typed, as what the keys do there depends on the language of the browser.
  const EXAMPLES = {
    "date": "2026-12-31", "time": "23:59", "datetime-local": "2026-12-31T23:59", "month": "2026-12", "week": "2026-W52",
    "color": "#ff8800", "range": "50",
  }
  // What is in them isn't text of the page.
  const SILENT = new Set(["script", "style", "noscript", "template", "select", "textarea", "datalist"])

  // Some problems go away in a moment, when the page is ready. Others never do.
  class Problem extends Error {
    constructor(message, isFinal = false) {
      super(message)
      this.isFinal = isFinal
    }
  }
  const fail = message => { throw new Problem(message) }
  const refuse = message => { throw new Problem(message, true) }

  const squish = text => (text ?? "").replace(/\s+/g, " ").trim()
  const has = (text, part) => squish(text).includes(squish(part))
  const quote = text => `"${text.length > 80 ? text.slice(0, 79) + "…" : text}"`
  const list = names => {
    const all = [...new Set(names.filter(Boolean))].map(quote)
    return all.slice(0, 20).join(", ") + (all.length > 20 ? ` and ${all.length - 20} more` : "")
  }

  // Whether people can see it. What has no box of its own is as visible as the element around it.
  const isVisible = element => getComputedStyle(element).display == "contents"
    ? !element.parentElement || isVisible(element.parentElement)
    : element.checkVisibility({ visibilityProperty: true, checkVisibilityCSS: true })

  // What people can read there, line by line, but written as in the HTML: styles may turn it into
  // capital letters.
  const read = element => {
    let text = ""
    const walk = node => {
      if (node.nodeType == Node.TEXT_NODE) {
        const { visibility, whiteSpaceCollapse } = getComputedStyle(node.parentElement)
        if (visibility == "visible") text += (whiteSpaceCollapse ?? "collapse") == "collapse" ? node.data.replace(/\s+/g, " ") : node.data
        return
      }
      if (node.nodeType != Node.ELEMENT_NODE || SILENT.has(node.localName)) return
      const { display } = getComputedStyle(node)
      if (display != "contents" && !node.checkVisibility()) return
      const edge = /^(inline|contents|ruby)/.test(display) ? "" : display == "table-cell" ? " " : "\n"
      text += node.localName == "br" ? "\n" : edge
      const isClosed = node.localName == "details" && !node.open
      for (const child of isClosed ? node.querySelectorAll(":scope > summary:first-of-type") : node.childNodes) walk(child)
      text += edge
    }
    walk(element)
    return text.split("\n").map(squish).filter(Boolean).join("\n")
  }

  const describe = element => {
    const tag = element.cloneNode(false).outerHTML.replace(/<\/[^>]*>$/, "")
    return tag.length > 120 ? tag.slice(0, 119) + "…" : tag
  }

  // What people call an element, the best name first.
  const namesOf = element => {
    const words = element => read(element) || element.textContent
    const ids = (element.getAttribute("aria-labelledby") ?? "").split(/\s+/).filter(Boolean)
    const labels = [...ids.map(id => element.ownerDocument.getElementById(id)).filter(Boolean), ...(element.labels ?? [])]
    const names = [element.getAttribute("aria-label"), ...labels.map(words)]
    if (!element.matches(FIELDS)) {
      names.push(element.localName == "input" ? element.value || { submit: "Submit", reset: "Reset" }[element.type] : words(element))
      names.push(...[element, ...element.querySelectorAll("img")].map(image => image.getAttribute("alt")))
    }
    return [...names, element.placeholder, element.title].map(squish).filter(Boolean)
  }

  const innermost = elements => elements.filter(element => !elements.some(other => other != element && element.contains(other)))

  // The one element with this name, or id. A part of the name is enough if no other has all of it.
  const choose = ([kind, kinds], candidates, wanted, isUsable = isVisible) => {
    wanted = squish(wanted)
    if (!wanted) refuse(`which ${kind}? It needs a name`)
    const find = elements => {
      const whole = elements.filter(element => [element.id, element.getAttribute("name"), ...namesOf(element)].includes(wanted))
      return innermost(whole.length ? whole : elements.filter(element => namesOf(element).some(name => name.includes(wanted))))
    }
    const all = [...candidates], usable = all.filter(isUsable), found = find(usable)
    if (found.length == 1) return found[0]
    if (found.length) fail(`there are ${found.length} ${kinds} ${quote(wanted)}: say which one with \`within\``)
    if (find(all).length) fail(`the ${kind} ${quote(wanted)} is hidden`)
    const others = list(usable.map(element => namesOf(element)[0] ?? element.getAttribute("name") ?? element.id))
    fail(`there is no ${kind} ${quote(wanted)}${others && `, only ${others}`}`)
  }

  // On a whole page, `html` is one of them.
  const all = (root, selector) => {
    const { ownerDocument } = root
    try {
      return [...(root == ownerDocument.documentElement ? ownerDocument : root).querySelectorAll(selector)]
    } catch {
      refuse(`${quote(selector)} is not a CSS selector`)
    }
  }
  const visible = (root, selector) => all(root, selector).filter(isVisible)

  // Go down step by step, each of which has to lead to one element. From a frame it goes on in its page.
  const describeStep = ({ css, text }) => quote(css) + (text === null ? "" : ` with ${quote(text)}`)
  const root = () => path.reduce((element, step) => {
    const { css, text } = step
    const elements = visible(element, css)
    const found = text === null ? elements : innermost(elements.filter(element => has(read(element), text)))
    if (found.length > 1) fail(`there are ${found.length} elements for ${describeStep(step)}`)
    if (!found.length) fail(!elements.length && all(element, css).length ? `${quote(css)} is hidden` : `there is no element for ${describeStep(step)}`)
    if (found[0].localName != "iframe") return found[0]
    return found[0].contentDocument?.documentElement ?? refuse(`the page in ${describeStep(step)} is from another site`)
  }, document.documentElement)

  const ensureEnabled = (element, name) => {
    if (element.matches(":disabled, [aria-disabled=true]")) fail(`${name} is disabled`)
  }

  // There are none while nobody can see the page.
  const nextFrame = () => new Promise(done => { requestAnimationFrame(done); setTimeout(done, 100) })

  // Whether an animation has an effect on it, or on something around it, and will come to an end.
  const isAnimated = element => element.ownerDocument.getAnimations().some(({ playState, pending, effect }) => {
    const { progress, endTime } = effect?.getComputedTiming() ?? {}
    return (playState == "running" || pending) && progress != null && endTime < Infinity && effect.target?.contains(element)
  })

  const scrollTo = element => element.scrollIntoView({ block: "center", inline: "center", behavior: "instant" })

  // A point in a frame, as it's seen from outside.
  const outward = (element, { x, y }) => {
    const frame = element.ownerDocument.defaultView.frameElement
    if (!frame) return { x, y }
    const box = frame.getBoundingClientRect(), { paddingLeft, paddingTop } = getComputedStyle(frame)
    return outward(frame, { x: x + box.x + frame.clientLeft + parseFloat(paddingLeft), y: y + box.y + frame.clientTop + parseFloat(paddingTop) })
  }

  // Where the mouse has to go: into the middle of the element, which has to stand still, and to be on
  // top of all others there. In a label it must not hit a link.
  const place = async (element, name) => {
    ensureEnabled(element, name)
    const box = () => {
      const boxes = [...element.getClientRects(), element.getBoundingClientRect()]
      return boxes.find(({ width, height }) => width > 0 && height > 0) ?? fail(`${name} has no size`)
    }
    const before = box()
    await nextFrame()
    const { x, y, width, height } = box()
    if (x != before.x || y != before.y || isAnimated(element)) fail(`${name} is moving`)
    const isLabel = element.localName == "label"
    const points = (isLabel ? [0.5, 0.05, 0.95] : [0.5]).map(part => ({ x: x + width * part, y: y + height / 2 }))
    const topOf = point => element.ownerDocument.elementFromPoint(point.x, point.y)
    const isFree = top => top && (element.contains(top) ? !isLabel || !top.closest(`${LINKS}, ${BUTTONS}`) : top.closest("label")?.control == element)
    const top = topOf(points[0]) ?? fail(`${name} is outside of the window`)
    return outward(element, points.find(point => isFree(topOf(point))) ?? fail(`${name} is covered by ${describe(top)}`))
  }

  // As if somebody had written it. Some libraries have a setter of their own, which isn't meant for that.
  const setValue = (field, value) => Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value").set.call(field, value)
  const change = element => {
    for (const event of ["input", "change"]) element.dispatchEvent(new Event(event, { bubbles: true }))
  }

  const answers = {
    // How much is still going on, once the page has found the time to begin what it has to do, and has
    // drawn so many frames. Turbo marks what it's about to replace, and the streams that are connected.
    async unrest(frames) {
      while (frames--) await nextFrame()
      await new Promise(done => setTimeout(done))
      const busy = "html[aria-busy], turbo-frame[busy], turbo-stream, turbo-cable-stream-source:not([connected])"
      return document.querySelectorAll(busy).length + (document.readyState != "complete")
    },
    async click(name) {
      const element = choose(["link or button", "links or buttons"], all(root(), `${LINKS}, ${BUTTONS}`), name)
      scrollTo(element)
      return place(element, quote(name))
    },
    async point() {
      return place(root(), path.length ? describeStep(path.at(-1)) : "the page")
    },
    scroll: () => scrollTo(root()),
    // Where to click for a box to be on, or off, unless it is. Many hide themselves in some way behind
    // a label that looks better.
    async toggle(type, name, isOn) {
      const kind = type == "radio" ? ["radio button", "radio buttons"] : ["checkbox", "checkboxes"]
      const isUsable = box => isVisible(box) || [...box.labels].some(isVisible)
      const box = choose(kind, all(root(), `input[type=${type}]`), name, isUsable)
      if (box.checked == isOn) return null
      ensureEnabled(box, quote(name))
      let problem
      for (const element of [box, ...box.labels].filter(isVisible)) {
        scrollTo(element)
        try {
          return await place(element, quote(name))
        } catch (error) {
          problem ??= error
        }
      }
      throw problem
    },
    // Prepare a field for the text that will be typed. False if it's there already.
    fill(name, text) {
      const field = choose(["field", "fields"], all(root(), FIELDS), name)
      if (field.localName == "select") refuse(`${quote(name)} has a list of options: use \`select\``)
      if (field.matches(CHOICES)) refuse(`${quote(name)} can't be written: use \`check\` or \`choose\``)
      if (field.type == "file") refuse(`${quote(name)} is for files: use \`attach_file\``)
      ensureEnabled(field, quote(name))
      if (field.readOnly) fail(`${quote(name)} is read-only`)
      scrollTo(field)
      field.focus()
      if (field.type in EXAMPLES) {
        setValue(field, text)
        const { type, value } = field
        const isTaken = { color: value == text.toLowerCase(), range: Number(value) == Number(text) }[type] ?? !value == !text
        if (!isTaken) refuse(`${quote(name)} can't be ${quote(text)}. It has to look like this: ${EXAMPLES[type]}`)
        change(field)
        return false
      }
      if (field.select) field.select()
      else field.ownerDocument.getSelection().selectAllChildren(field)
      return true
    },
    fill_rich_text(name, html) {
      const editor = choose(["editor", "editors"], all(root(), "trix-editor"), name)
      if (!editor.editor) fail(`the editor ${quote(name)} isn't ready`)
      editor.editor.loadHTML(html)
    },
    select(option, name, isOn) {
      const field = choose(["list", "lists"], all(root(), "select"), name)
      ensureEnabled(field, quote(name))
      const options = [...field.options], wanted = squish(option)
      const chosen = options.find(o => [squish(o.label), squish(o.text), o.value].includes(wanted)) ?? options.find(o => squish(o.text).includes(wanted))
      const others = list(options.map(o => squish(o.text)))
      if (!chosen) fail(`${quote(name)} has no option ${quote(wanted)}${others && `, only ${others}`}`)
      ensureEnabled(chosen, quote(wanted))
      if (!isOn && !field.multiple) refuse(`${quote(name)} always has one option: \`select\` another`)
      field.focus()
      if (chosen.selected == isOn) return
      chosen.selected = isOn
      change(field)
    },
    text: () => read(root()),
    html: () => root().outerHTML,
    has_text: text => has(read(root()), text),
    text_is_there(text) {
      const all = read(root())
      if (!has(all, text)) fail(`${quote(squish(text))} isn't there. What can be read is:\n${all}`)
    },
    text_is_gone(text) {
      if (has(read(root()), text)) fail(`${quote(squish(text))} is still there`)
    },
    texts: selector => visible(root(), selector).map(element => squish(read(element))),
    has_texts(selector, expected) {
      const texts = answers.texts(selector)
      if (texts.join("\n") != expected.map(squish).join("\n")) fail(`what can be read in ${quote(selector)} is ${JSON.stringify(texts)}`)
    },
    count: selector => visible(root(), selector).length,
    is_there(selector) {
      const element = root()
      if (!visible(element, selector).length) fail(all(element, selector).length ? `${quote(selector)} is hidden` : `there is no element for ${quote(selector)}`)
    },
    is_gone(selector) {
      const { length } = visible(root(), selector)
      if (length) fail(`there ${length == 1 ? "is an element" : `are ${length} elements`} for ${quote(selector)}`)
    },
    has_count(selector, count) {
      const { length } = visible(root(), selector)
      if (length != count) fail(`there ${length == 1 ? "is 1 element" : `are ${length} elements`} for ${quote(selector)} instead of ${count}`)
    },
    attribute: name => root().getAttribute(name),
    value(name) {
      const field = choose(["field", "fields"], all(root(), FIELDS), name, box => isVisible(box) || [...(box.labels ?? [])].some(isVisible))
      if (field.localName == "select") return [...field.selectedOptions].map(option => squish(option.text)).join(", ")
      if (field.matches(CHOICES)) return field.checked ? "on" : "off"
      return field.value === undefined || field.localName == "trix-editor" ? read(field) : field.value
    },
    has_value(name, expected) {
      const value = answers.value(name)
      if (value != expected) fail(`${quote(name)} is ${quote(value)} instead of ${quote(expected)}`)
    },
    // Why the browser doesn't send a form: it goes to the field that isn't right.
    objection() {
      const field = document.activeElement
      return field?.matches(":invalid") ? `the browser objects to ${quote(namesOf(field)[0] ?? field.name ?? field.id)}: ${field.validationMessage}` : null
    },
    path: () => location.pathname + location.search,
    has_path(expected) {
      const actual = expected.includes("?") ? location.pathname + location.search : location.pathname
      if (actual != expected) fail(`this is ${actual} instead of ${expected}`)
    },
    title: () => document.title,
    has_title(expected) {
      if (document.title != expected) fail(`the title is ${quote(document.title)} instead of ${quote(expected)}`)
    },
    // The field itself. It may be hidden, with something nicer in front of it.
    file: name => choose(["field for files", "fields for files"], all(root(), "input[type=file]"), name, () => true),
  }

  try {
    const value = await answers[question](...details)
    return question == "file" ? value : { value }
  } catch (error) {
    if (!(error instanceof Problem)) throw error
    if (question == "file") return error.message
    return { problem: error.message, is_final: error.isFinal }
  }
})
