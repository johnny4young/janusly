# Templates and expressions

Janusly templates are deterministic data projection, not executable code.

```text
{{context.input.customerId}}
{{context.fetch.output.json.total}}
{{catalog("service", context.trigger.output.service, "owner_team.approver")}}
{{coalesce(catalog("service", context.trigger.output.service).owner_team.approver, "oncall-lead")}}
{{secret.billing_token}}
{{env.JANUSLY_CRED_PARTNER}}
```

Ordinary `context.*` paths read run input and completed task output.
`{{secret.NAME}}` resolves the run organization's credential of kind
`template_secret` whose name matches `NAME` ignoring case. The task fails with
`Missing secret` when no such credential exists, when it has expired, when two
names differ only by case, or when its value is shorter than four characters,
the length below which values are not redacted. Names starting with `JANUSLY_`
are reserved and always read as missing. A resolved value is redacted from
events, task state, run output and errors.

Every other kind, including `generic`, `github_token` and `postgres`, never
resolves here. Choosing `template_secret` is how an administrator lets any
workflow author send the value to a destination the author picks; integration
tools keep sending their own kinds only to their provider.

Environment references are restricted by the credential environment
policy. Reserved platform names read as unset rather than revealing whether a
secret exists; tenant-owned process values should use the `JANUSLY_CRED_`
prefix or an explicitly allowlisted ordinary variable.

Condition expressions support a bounded set of boolean, equality, ordered, and
membership operators plus inline `catalog(...)` and `coalesce(...)` lookups.
They do not execute arbitrary functions or code.

Inline `catalog(type, key, path)` and `catalog(type, key).path` resolve
org-scoped organization-catalog metadata within the same 2-hop bound as
`catalog.lookup` (2-arg form without a suffix returns the entry object).
`coalesce(a, b, ...)` returns the first non-null, non-empty-string value; inside
templates, unresolved earlier arguments do not fail `templatePolicy: "strict"`
when a later fallback resolves. Lookup errors fail closed: an invalid lookup
fails the node or skips the edge, and a catalog outage on an edge or a declared
output rolls the completion back for retry instead of skipping the branch.
A call that could never resolve is rejected on save. Call arguments cannot read
`env.*` or `secret.*`; use `{{env.NAME}}` or `{{secret.NAME}}` on its own.
Recovery detectors (`passWhen`) cannot use either call.

A condition node renders `{{...}}` before it parses its expression, so run data
could add a call there. Saving a condition that mixes `{{...}}` with `catalog(`
is rejected; pass the path directly, as in
`catalog("service", context.input.s).tier === "tier-1"`. While a condition runs,
a `catalog()` call in an expression written with `{{...}}` fails the step.

A router candidate's `condition` keeps run data as a literal too: a value that
contains quotes, operators or a call is compared as text. Quote a text value, as
in `"{{context.a.output.tier}}" === "high"`; without quotes only a number, a
boolean, `null` or an array has a value. The same holds for each item of an array
literal, as in `context.a.output.level in [1, {{context.b.output.level}}]`. A
condition that cannot be evaluated, such as one that mixes `{{...}}` with
`catalog(`, makes its candidate ineligible, and the run records a
`router.condition_failed` event with the reason.

A value from a run is never read as a template. When a loop, a crew agent or a
transform receives text that contains `{{...}}`, that text is passed on as it is;
only the references written in the workflow resolve. In those steps an
`{{inputs.*}}` reference may lead to another one, up to four in a row; a longer
chain, or one that comes back to itself, reads as unresolved.

Edge conditions and outputs read the run input as `context.input`. It was always
missing there in earlier versions, so a saved workflow can now evaluate
differently: with input `{"v": "a"}`, `context.input.v === "a"` was false and is
now true, and `!context.input.v` was true and is now false.

`templatePolicy: "strict"` fails a task when an ordinary path is unresolved.
The default policy records a bounded `template.unresolved_path` event and
returns an empty value. Stream values cannot be persisted or interpolated.
