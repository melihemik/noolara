// Registers the Stimulus controllers of the import map by the names of their files:
// "controllers/admin/user_form_controller" is `data-controller="admin--user-form"`.

const loaded = new WeakMap()

function controllersIn(directory) {
  const map = JSON.parse(document.querySelector("script[type=importmap]")?.textContent || "{}")
  const modules = Object.keys(map.imports || {})
  return modules
    .filter((module) => module.startsWith(`${directory}/`) && module.endsWith("_controller"))
    .map((module) => [identifierOf(module.slice(directory.length + 1)), module])
}

function identifierOf(file) {
  return file.replace(/_controller$/, "").replaceAll("/", "--").replaceAll("_", "-")
}

async function load(identifier, module, application) {
  if (!loaded.has(application)) loaded.set(application, new Set())
  const identifiers = loaded.get(application)
  if (identifiers.has(identifier)) return
  identifiers.add(identifier)
  try {
    const { default: controller } = await import(module)
    application.register(identifier, controller)
  } catch (error) {
    identifiers.delete(identifier)
    console.error(`The controller "${identifier}" (${module}) could not be loaded:`, error)
  }
}

// Load all controllers of a directory now.
export function eagerLoadControllersFrom(directory, application) {
  controllersIn(directory).forEach(([identifier, module]) => load(identifier, module, application))
}

// Load each controller when an element of the page first asks for it.
export function lazyLoadControllersFrom(directory, application, root = document) {
  const controllers = new Map(controllersIn(directory))
  const attribute = application.schema.controllerAttribute

  const loadFor = (element) => {
    for (const identifier of (element.getAttribute(attribute) || "").split(/\s+/)) {
      if (controllers.has(identifier)) load(identifier, controllers.get(identifier), application)
    }
  }
  const loadWithin = (node) => {
    if (node instanceof Element && node.hasAttribute(attribute)) loadFor(node)
    node.querySelectorAll?.(`[${attribute}]`).forEach(loadFor)
  }

  loadWithin(root)
  new MutationObserver((changes) => {
    for (const { type, target, addedNodes } of changes) {
      if (type === "attributes") loadFor(target)
      else addedNodes.forEach(loadWithin)
    }
  }).observe(root, { attributeFilter: [attribute], childList: true, subtree: true })
}
