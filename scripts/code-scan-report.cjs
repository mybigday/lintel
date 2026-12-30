#!/usr/bin/env node
// Merge the results of the Code Scan workflow into one Markdown report on stdout.
//
// Usage: node scripts/code-scan-report.cjs <results-dir>
//   opengrep.json                            scripts/opengrep-scan.sh (new findings only in a PR)
//   zizmor.json, zizmor.base.json            zizmor --format=json-v1
//   cargo-deny.jsonl, cargo-deny.base.jsonl  cargo-deny --format json (absent: not needed)
//
// In a pull request (SCAN_SCOPE=changed) the exit code is 1 when a tool has a finding that the base
// commit does not have. The exit code is 2 when the result of a tool is missing or not complete, so
// a broken scan is not a green scan.
const fs = require('fs')
const path = require('path')

const icons = {
  ERROR: '🛑',
  WARNING: '⚠️',
  default: 'ℹ️',
}

const ZIZMOR_SEVERITY = { High: 'ERROR', Medium: 'WARNING' }

// GitHub rejects a comment of more than 65536 characters.
const MAX_COMMENT_LENGTH = 60000

// Issue: { rule, severity, note, description, path, line, endLine, label, key }
// `key` identifies an issue in the base and in the head commit, so it has no line number.

const parseOpengrep = (text) => {
  const results = JSON.parse(text)
  // A `warn` error is about one rule or one file. An `error` one means that rules did not run.
  const fatal = results.errors.find(({ level }) => level === 'error')
  if (fatal) throw new Error(fatal.message.trim().split('\n')[0])
  const issues = new Map()
  for (const { check_id: id, path: file, start, end, extra } of results.results) {
    const rule = id.split('.').pop()
    const { category, cwe } = extra.metadata
    // The njsscan rules have no category. All of them are security rules, also the INFO ones.
    if (category && (category !== 'security' || extra.severity === 'INFO')) continue
    // Some rules report the same line more than one time.
    issues.set(`${rule}:${file}:${start.line}`, {
      rule,
      severity: extra.severity,
      note: [cwe].flat()[0]?.replace(/^cwe/, 'CWE'),
      description: extra.message,
      path: file,
      line: start.line,
      endLine: end.line,
    })
  }
  return { issues: [...issues.values()], errors: results.errors }
}

const parseZizmor = (text) => {
  const issues = JSON.parse(text)
    .filter(({ ignored, determinations }) => !ignored && ZIZMOR_SEVERITY[determinations.severity])
    .map(({ ident, desc, url, determinations, locations }) => {
      const { symbolic, concrete } = locations.find((l) => l.symbolic.kind === 'Primary')
      const file = symbolic.key.Local.verbatim_path.replace(/^\.\//, '')
      // Job and field names, without the step index: a new step must not make old issues new.
      const route = symbolic.route.route.flatMap(({ Key }) => (Key ? [Key] : [])).join('.')
      const fragment = symbolic.feature_kind.Subfeature?.fragment
      // Without the version, so an update of an action does not make an old issue new.
      const subject = (fragment?.Raw || fragment?.Regex || '').replace(/@[^@]*$/, '')
      const line = concrete.location.start_point.row + 1
      return {
        rule: ident,
        severity: ZIZMOR_SEVERITY[determinations.severity],
        note: url,
        description: desc,
        path: file,
        line,
        endLine: line,
        key: [ident, file, route, subject].join('|'),
      }
    })
  return { issues, errors: [] }
}

const parseCargoDeny = (text) => {
  const lines = text
    .split('\n')
    .filter(Boolean)
    .map((line) => JSON.parse(line))
  // cargo-deny writes the summary last. Without it, the check stopped before the end.
  if (!lines.some(({ type }) => type === 'summary')) throw new Error('cargo-deny has no summary')
  const issues = new Map()
  for (const { type, fields } of lines) {
    if (type !== 'diagnostic' || fields.severity !== 'error') continue
    const krate = fields.graphs?.[0]?.Krate
    const rule = fields.advisory?.id || fields.code
    const crate = krate ? `${krate.name} ${krate.version}` : ''
    issues.set(`${rule}:${crate}`, {
      rule,
      severity: 'ERROR',
      note: fields.code,
      description: fields.advisory?.title || fields.message,
      path: 'native/Cargo.lock',
      label: crate,
      key: [rule, krate?.name].join('|'),
    })
  }
  return { issues: [...issues.values()], errors: [] }
}

const TOOLS = [
  {
    name: 'Opengrep',
    target: 'JavaScript, TypeScript, Rust and other languages',
    file: 'opengrep.json',
    parse: parseOpengrep,
  },
  {
    name: 'zizmor',
    target: 'GitHub Actions',
    file: 'zizmor.json',
    base: 'zizmor.base.json',
    parse: parseZizmor,
  },
  {
    name: 'cargo-deny',
    target: 'Rust dependencies',
    file: 'cargo-deny.jsonl',
    base: 'cargo-deny.base.jsonl',
    parse: parseCargoDeny,
    optional: true,
  },
]

// The issues of `head` that `base` does not have. When a key is there more often than in the
// base, the last ones count as new.
const selectNewIssues = (head, base) => {
  const known = new Map()
  for (const { key } of base) known.set(key, (known.get(key) || 0) + 1)
  return head.filter(({ key }) => {
    const count = known.get(key) || 0
    known.set(key, count - 1)
    return count <= 0
  })
}

const loadTool = (tool, dir, isPullRequest) => {
  const file = path.join(dir, tool.file)
  if (tool.optional && !fs.existsSync(file)) return { ...tool, skipped: true, issues: [] }
  try {
    const { issues, errors } = tool.parse(fs.readFileSync(file, 'utf8'))
    if (!isPullRequest || !tool.base) return { ...tool, issues, errors }
    const base = tool.parse(fs.readFileSync(path.join(dir, tool.base), 'utf8')).issues
    const newIssues = selectNewIssues(issues, base)
    return { ...tool, issues: newIssues, existing: issues.length - newIssues.length, errors }
  } catch (error) {
    return { ...tool, failure: error.message, issues: [] }
  }
}

const createReport = (dir, { isPullRequest, urlBase }) => {
  const tools = TOOLS.map((tool) => loadTool(tool, dir, isPullRequest))

  const fileLink = (file, lineRange, label) => {
    const text = label || (lineRange ? `${file}:${lineRange}` : file)
    if (!urlBase) return `\`${text}\``
    return `[${text}](${urlBase}/${file}${lineRange ? `#${lineRange}` : ''})`
  }

  const scope = isPullRequest
    ? 'Scope: the new issues of this pull request'
    : 'Scope: whole repository'

  const status = ({ failure, skipped, issues, existing }) => {
    if (failure) return '🛑 No result'
    if (skipped) return 'Not changed'
    return `${issues.length}${existing ? ` (and ${existing} from before this pull request)` : ''}`
  }

  let report = `# Security issues

${scope}

| Tool | Scans | Issues |
|---|---|---|
${tools.map((t) => `| ${t.name} | ${t.target} | ${status(t)} |`).join('\n')}

---

`

  for (const { name, issues } of tools) {
    if (!issues.length) continue
    report += `## ${name}\n\n`
    const rules = new Map()
    for (const issue of issues) rules.set(issue.rule, [...(rules.get(issue.rule) || []), issue])
    rules.forEach((ruleIssues, rule) => {
      const [{ severity, note, description }] = ruleIssues
      const icon = icons[severity] || icons.default
      report += `### ${icon} [${severity}] [${rule}] ${note || ''}
> ${description.trim().replace(/\s*\n\s*/g, ' ')}
`
      for (const { path: file, line, endLine, label } of ruleIssues) {
        const lineRange = line && (line === endLine ? `L${line}` : `L${line}-L${endLine}`)
        report += `- ${fileLink(file, lineRange, label)}\n`
      }
      report += '\n'
    })
  }

  const failures = tools.filter(({ failure }) => failure)
  if (!failures.length && !tools.some(({ issues }) => issues.length)) report += 'No issues 🎉'

  // A rule time-out or a parse error means that a tool did not scan all of a file, so issues in it
  // can be missing above. A tool gives one error for each rule, so show each file and kind once.
  const scanErrors = new Map()
  for (const { name, errors = [] } of tools) {
    for (const error of errors) {
      const file = error.path || error.spans?.[0]?.file
      // `type` is a string ("Timeout") or a list that starts with the kind ("PartialParsing", ...).
      const kind = (Array.isArray(error.type) ? error.type[0] : error.type) || 'Error'
      scanErrors.set(`${name}:${kind}:${file}`, { name, file, kind })
    }
  }
  if (scanErrors.size || failures.length) {
    report = `${report.trimEnd()}

### ${icons.WARNING} Scan errors
> The tools did not scan all of these files, so this report can miss issues in them.
`
    for (const { name, failure } of failures) report += `- ${name}: no result (${failure})\n`
    scanErrors.forEach(({ name, file, kind }) => {
      report += `- ${name}: ${file ? fileLink(file) : '(no file)'}: ${kind}\n`
    })
  }

  if (isPullRequest && report.length > MAX_COMMENT_LENGTH) {
    report = `${report.slice(0, MAX_COMMENT_LENGTH)}

(The report is too long. See the workflow artifact for all results.)`
  }

  let exitCode = 0
  if (isPullRequest && tools.some(({ issues }) => issues.length)) exitCode = 1
  if (failures.length) exitCode = 2
  return { report, exitCode }
}

module.exports = { createReport }

if (require.main === module) {
  const { report, exitCode } = createReport(process.argv[2], {
    isPullRequest: process.env.SCAN_SCOPE === 'changed',
    urlBase: process.env.URL_BASE,
  })
  console.log(report)
  process.exitCode = exitCode
}
