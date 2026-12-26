# Janusly Documentation

Reference hub for operators, workflow authors, external agent users, and contributors.

## Getting Started & Demos

- [README](../README.md) — overview, local quickstart, and container run instructions
- [Guided Demos](demos/README.md) — walkthroughs including [PagerDuty on-call assurance](demos/pagerduty-on-call-assurance.md) and [failed workflow recovery](demos/failed-workflow-recovery.md)
- [Development Guide](development.md) — local stack, test lanes, schema workflow, and qualification commands
- [Contributing Guide](../CONTRIBUTING.md) — prerequisites, PR checklist, and licensing

## Authoring & Workflows

- [Workflows](workflows.md) — workflow definitions, versions, and rollouts
- [Nodes](nodes.md) — supported workflow node types and contracts
- [Templates](templates.md) — built-in workflow templates
- [AI Authoring & Recovery](ai.md) — AI pipeline, fallback envelopes, and cost controls
- [Memory Policy](memory-policy.md) ([Español](memory-policy-es.md)) — tenant memory consent and retention

## External Agents & MCP

- [MCP & Hooks Bridge](mcp.md) — connecting Claude Code, Codex, and Cursor over remote MCP and signed hooks
- [Agent Platform Architecture](architecture/agent-platform.md) — external agent identity, Tool Gates, Publish Requests, and Run Map

## Operations & Deployment

- [Configuration](configuration.md) and [Environment Reference](environment-reference.md)
- [Local Deployment](local-deployment.md) and [Railway Deployment](railway.md)
- [Observability](observability.md) — Prometheus metrics, OpenTelemetry traces, and alerts
- [API Guide](api.md) — `/v1` OpenAPI contract and control-plane endpoints
- [Releasing](RELEASING.md) — release gates and supply-chain verification

## Architecture Reference

- [Auth & Identity](architecture/auth-and-identity.md)
- [AI Pipeline](architecture/ai-pipeline.md)
- [API Contract](architecture/api-contract.md)
- [Database Schema](architecture/database-schema.md)
- [Run Model](architecture/run-model.md) and [Engine Persistence](architecture/engine-persistence.md)
- [Recovery](architecture/recovery.md)
- [Scheduler & Crons](architecture/scheduler-and-crons.md)
- [Integrations](architecture/integrations.md)
- [MCP Client](architecture/mcp-client.md) and [MCP Server](architecture/mcp-server.md)
- [Web Frontend](architecture/web-frontend.md)
- [Platform Services](architecture/platform-services.md)
