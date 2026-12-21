/**
 * Production-only removal of vendor bytes Janusly never runs.
 *
 * Lucide's per-element React keys are random strings gzip cannot compress, and
 * static icon children reconcile by index without them. An unused React Flow
 * memo factory can be removed without dropping its exported API. d3-color and
 * most of d3-transition serve attr/style tweens; React Flow only runs zoom tweens.
 */

import { parseSync } from 'oxc-parser'

const REACT_FLOW_MODULE = /\/@xyflow\/react\/dist\/index\.js$/
const LUCIDE_ICON = /\/lucide-react\/dist\/esm\/icons\/[^/]+\.mjs$/
const LUCIDE_KEY = /,\s*key:\s*"[^"]*"/g
const D3_TRANSITION_MODULE = /\/d3-transition\/dist\/d3-transition\.mjs$/
const UNUSED_TRANSITION_METHODS = new Set([
  'attr', 'attrTween', 'delay', 'easeVarying', 'end', 'filter', 'merge', 'remove',
  'select', 'selectAll', 'style', 'styleTween', 'text', 'textTween', 'transition',
])
const D3_COLOR_STUB = '\0janusly-d3-color'

/** React.memo stores the component; it does not render it. Keep the full API
 * when imported, but let tree shaking drop the unused resize-control factory.
 * Check the binding and unevaluated argument so a dependency update cannot
 * silently extend this annotation to a call with initialization side effects.
 */
function annotateResizeControl(code) {
  const { program, errors } = parseSync('react-flow.js', code, { sourceType: 'module' })
  if (errors.length > 0) throw new Error(`React Flow module failed to parse: ${errors[0].message}`)
  const body = program.body
  const local = body.filter((node) => node.type === 'ExportNamedDeclaration')
    .flatMap((node) => node.specifiers)
    .find((node) => node.exported.name === 'NodeResizeControl')?.local.name
  const declaration = body.flatMap((node) => node.type === 'VariableDeclaration' ? node.declarations : [])
    .find((node) => node.id.type === 'Identifier' && node.id.name === local)
  const call = declaration?.init
  const memoBinding = body.filter((node) => node.type === 'ImportDeclaration' && node.source.value === 'react')
    .flatMap((node) => node.specifiers)
    .find((node) => node.type === 'ImportSpecifier' && node.imported.name === 'memo')
  const component = call?.arguments?.[0]
  if (
    !memoBinding
    || call?.type !== 'CallExpression'
    || call.callee.type !== 'Identifier'
    || call.callee.name !== memoBinding.local.name
    || call.arguments.length !== 1
    || component.type !== 'Identifier'
    || !body.some((node) => node.type === 'FunctionDeclaration' && node.id?.name === component.name)
  ) {
    throw new Error('React Flow resize-control factory changed; review its pure annotation')
  }
  return code.slice(0, call.start) + '/* @__PURE__ */ ' + code.slice(call.start)
}

/** Replace the transition methods React Flow never calls with a thrower; the
 * unused implementations then drop out of the bundle. */
function stubUnusedTransitionMethods(code) {
  const { program, errors } = parseSync('d3-transition.mjs', code, { sourceType: 'module' })
  if (errors.length > 0) throw new Error(`d3-transition failed to parse: ${errors[0].message}`)
  const prototype = program.body
    .flatMap((node) => node.type === 'ExpressionStatement' ? [node.expression] : [])
    .filter((node) => node.type === 'AssignmentExpression' && node.right.type === 'AssignmentExpression')
    .map((node) => node.right.right)
    .find((node) => node.type === 'ObjectExpression'
      && node.properties.some((property) => property.key?.name === 'easeVarying'))
  const targets = (prototype?.properties ?? [])
    .filter((property) => UNUSED_TRANSITION_METHODS.has(property.key?.name))
  if (targets.length !== UNUSED_TRANSITION_METHODS.size || targets.some((property) => property.value.type !== 'Identifier')) {
    throw new Error('d3-transition prototype changed; review the unused method list')
  }
  let out = code
  for (const property of targets.sort((a, b) => b.value.start - a.value.start)) {
    out = out.slice(0, property.value.start) + 'janusly_unsupported_method' + out.slice(property.value.end)
  }
  return `${out}\nfunction janusly_unsupported_method() { throw new Error('Unsupported d3 transition method') }\n`
}

export function trimVendor() {
  return {
    name: 'janusly-trim-vendor',
    apply: 'build',
    enforce: 'pre',
    resolveId(source) {
      if (source === 'd3-color') return D3_COLOR_STUB
      return null
    },
    load(id) {
      if (id === D3_COLOR_STUB) {
        return 'export function color() { return null }\nexport { color as rgb, color as hsl, color as lab, color as hcl, color as cubehelix }'
      }
      return null
    },
    transform(code, id) {
      if (REACT_FLOW_MODULE.test(id)) return { code: annotateResizeControl(code), map: null }
      if (D3_TRANSITION_MODULE.test(id)) return { code: stubUnusedTransitionMethods(code), map: null }
      if (!LUCIDE_ICON.test(id)) return null
      return { code: code.replace(LUCIDE_KEY, ''), map: null }
    },
  }
}
