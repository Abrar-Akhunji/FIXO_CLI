# FIXO documentation

## Native CLI · Rust preview

- [Build, verify a signed archive or install the binary](migration/README.md#try-it)
- [Configure models, credentials and fallback](migration/README.md#provider-configuration)
- [Terminal, headless tasks and run history](migration/README.md#native-workflows)
- [Review permissions before allowing external programs](migration/README.md#explicit-grants)
- [Migrate a v1 profile or roll back an import](migration/README.md#migration-and-rollback)
- [Measure accuracy with a local model](migration/live-baseline.md)
- [Test and package the workspace](migration/README.md#maintenance-and-acceptance)

The [compatibility inventory](migration/parity.json) links legacy behavior to Rust tests. The [tool](migration/tool-contracts.json) and [provider](migration/provider-contracts.json) schemas are captured from v1.

## TypeScript CLI · npm v1

The [v1 guide](v1.md) covers setup, tool use, the dashboard and headless completion. The [resilience](RESILIENCE.md) and [safety](SAFETY.md) notes describe the TypeScript runtime.

## Project history

See the [changelog](../CHANGELOG.md) for changes. The [stabilization plan](STABILIZATION_PLAN.md) and [product memo](PRODUCT_DIRECTION_2026-12-17.md) are historical documents.

## Website

[fixo.firehox.com](https://fixo.firehox.com/) uses the static files in [website](../website). To preview them from the repository root, run `python3 -m http.server 8080 --bind 127.0.0.1 --directory website` and open `http://127.0.0.1:8080/`. Deploy only the contents of that directory. No Node build or provider credentials are needed. Check the OS selector, example commands and signature link when changing the release workflow.
