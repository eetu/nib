# nib task runner. `just` with no args lists recipes.
#
# Two build inputs: the Rust `core/` crate (nib-core) compiled to WASM, and the
# SvelteKit frontend that consumes it via a `link:` dep (frontend imports `nib-core`,
# resolved to ../core/pkg). The frontend recipes build the core first. See CLAUDE.md
# and the roadmap — the model/geometry/op engine lives in the Rust core.
#
# Yarn = the repo-vendored release (pinned by yarnPath in frontend/.yarnrc.yml),
# run via node. No global yarn / corepack needed.

default:
    @just --list

# Build the Rust core → WASM (core/pkg), consumed by the frontend link: dep.
# (dev/install use this directly — unoptimized + fast; `build` adds opt-core.)
build-core:
    wasm-pack build core --target web

# Size-optimize the core .wasm with binaryen. Skipped if wasm-opt is absent (it's a
# size nicety, not required). Modern rustc emits post-MVP wasm features, so
# --all-features tells wasm-opt to accept them; wasm-pack's bundled wasm-opt is too
# old, hence a standalone binaryen (`brew install binaryen`, or apt in CI).
opt-core: build-core
    if command -v wasm-opt >/dev/null 2>&1; then cp core/pkg/nib_core_bg.wasm /tmp/nib_core_unopt.wasm; wasm-opt -Oz --enable-bulk-memory --enable-bulk-memory-opt --enable-mutable-globals --enable-sign-ext --enable-nontrapping-float-to-int core/pkg/nib_core_bg.wasm -o core/pkg/nib_core_bg.wasm || cp /tmp/nib_core_unopt.wasm core/pkg/nib_core_bg.wasm; else echo "wasm-opt (binaryen) not found — shipping the unoptimized core .wasm"; fi

# Native core tests (the correctness oracle as the model is ported into Rust).
test-core:
    cargo test -p nib-core

# Backend tests (native — the axum server links nib-core directly).
test-backend:
    cargo test -p nib-backend

# Install frontend deps. Builds the core first so the link: dep resolves.
install: build-core
    cd frontend && node .yarn/releases/yarn-*.cjs install

# Dev: the backend (bacon, :4321) AND the frontend (Vite, :5173, connected mode) together, so
# co-editing works from one command. Ctrl-C stops both. The SPA proxies /api,/mcp,/ws to the
# backend; bacon hot-reloads the Rust on change. Frontend-only: `just dev-frontend`.
#
# NIB_DEV_AUTH=1 stands in for kanidm locally: it synthesizes a `developer` identity, seeds it with
# NIB_DEV_TOKEN so a local MCP client works with no setup, allows a random ephemeral SESSION_KEY,
# and re-enables the permissive CORS the :5173 → :4321 split needs. Never set in production.
dev: build-core
    #!/usr/bin/env bash
    set -euo pipefail
    trap 'kill 0' EXIT
    ( cd backend && NIB_DEV_AUTH=1 bacon --headless -j run ) &
    cd frontend && VITE_NIB_BACKEND=1 node .yarn/releases/yarn-*.cjs dev

# Frontend dev server only (:5173) — standalone local editor, no backend.
dev-frontend: build-core
    cd frontend && node .yarn/releases/yarn-*.cjs dev

# Production build → frontend/dist (size-optimized core .wasm).
build: opt-core
    cd frontend && node .yarn/releases/yarn-*.cjs build

# Phase C backend (:4321): build the SPA, then serve it + the projects API/MCP/WS through **bacon**
# (auto-reloads the Rust on source changes; `cargo install bacon`). Links nib-core natively — the
# same engine the browser drives via WASM. Runs from backend/, so NIB_DIST defaults to
# ../frontend/dist, NIB_DB→backend/nib.db, NIB_DEV_TOKEN→nib-dev-token, NIB_PORT→4321.
#
# NOTE: the SPA built by `just build` has connected mode OFF (no VITE_NIB_BACKEND), so this serves
# the standalone editor over the backend's API. Use `just dev` for the co-editing surface.
backend: build
    cd backend && NIB_DEV_AUTH=1 bacon --headless -j run

# Typecheck + Biome (lint + format check).
validate:
    cd frontend && node .yarn/releases/yarn-*.cjs validate

# Unit tests (frontend + core).
test: test-core
    cd frontend && node .yarn/releases/yarn-*.cjs test

# Browser smoke tests (Playwright) — drives the real app against a production build.
test-e2e: build
    cd frontend && node .yarn/releases/yarn-*.cjs test:e2e

# Autofix lint + format.
fix:
    cd frontend && node .yarn/releases/yarn-*.cjs lint:fix

# The editor for the npm package (npm/app): connected mode, served at the root of nib's origin.
npm-app: opt-core
    cd frontend && env -u BASE_PATH VITE_NIB_BACKEND=1 node .yarn/releases/yarn-*.cjs build
    node npm/scripts/app.mjs

# This machine's nib-backend into its npm platform package, so `just npm-smoke` runs it for real.
npm-binary:
    cargo build --release -p nib-backend
    p="$(node -p 'process.platform + "-" + process.arch')" && mkdir -p "npm/platforms/$p/bin" && cp target/release/nib-backend "npm/platforms/$p/bin/nib"

# The npm package's gate + publish smoke (stand-ins for what npm-app/npm-binary haven't placed).
npm-smoke:
    cd npm && node .yarn/releases/yarn-*.cjs install && node .yarn/releases/yarn-*.cjs validate && node .yarn/releases/yarn-*.cjs smoke

# Open the release pull request for a version (`--draft` to hold it): CI's Ship job merges it,
# tags it and publishes once it is green.
release version *flags:
    scripts/release.sh {{version}} {{flags}}
