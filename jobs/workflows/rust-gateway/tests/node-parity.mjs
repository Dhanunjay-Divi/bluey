#!/usr/bin/env node
// Offline-only differential harness.  It evaluates the checked-in TypeScript
// request handler in a Node 24 VM; it never starts the gateway or opens a
// socket.  argv[2] is the already-built Rust fixture and argv[3], when given,
// is an explicit gateway.ts path.
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { timingSafeEqual } from "node:crypto";
import { readFileSync, realpathSync, statSync } from "node:fs";
import { stripTypeScriptTypes } from "node:module";
import { dirname, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { isDeepStrictEqual } from "node:util";
import vm from "node:vm";
import { Readable } from "node:stream";

const TOKEN = "workflow-gateway-fixture-token-2026";
const MAX_INPUT_BYTES = 512 * 1024;
const MAX_OUTPUT_BYTES = 1024 * 1024;
const COMMAND_PATH = "/workflow-commands";
const RECONCILIATION_PATH = "/workflow-command-reconciliations";
const CLEANUP_PATH = "/workflow-cleanup";
const here = dirname(fileURLToPath(import.meta.url));
const defaultGateway = resolve(here, "../../src/gateway.ts");

function fail(reason) {
  throw new Error(`node_gateway_parity_${reason}`);
}

function exactRegular(path, label, maximum = MAX_INPUT_BYTES) {
  const absolute = realpathSync(path);
  const stat = statSync(absolute);
  assert(stat.isFile() && stat.size > 0 && stat.size <= maximum, `${label}_regular`);
  return absolute;
}

function readUtf8(path, label) {
  return readFileSync(exactRegular(path, label), "utf8");
}

function verifyRouteLiteral(source, name, value, label) {
  const expression = new RegExp(
    `export\\s+const\\s+${name}\\s*=\\s*["']${value.replace(/[/.]/g, "\\$&")}["']\\s*;`,
  );
  assert(expression.test(source), `${label}_route_literal`);
}

function sentinel(name) {
  return () => fail(`unexpected_${name}`);
}

function syntheticModule(context, identifier, values) {
  return new vm.SyntheticModule(Object.keys(values), function initialize() {
    for (const [key, value] of Object.entries(values)) this.setExport(key, value);
  }, { context, identifier });
}

async function loadCurrentHandler(gatewayPath) {
  const gateway = readUtf8(gatewayPath, "gateway");
  const sourceRoot = dirname(gatewayPath);
  const service = readUtf8(resolve(sourceRoot, "gateway-service.ts"), "gateway_service");
  const cleanup = readUtf8(resolve(sourceRoot, "gateway-cleanup-service.ts"), "gateway_cleanup_service");
  verifyRouteLiteral(service, "WORKFLOW_COMMAND_PATH", COMMAND_PATH, "command");
  verifyRouteLiteral(service, "WORKFLOW_COMMAND_RECONCILIATION_PATH", RECONCILIATION_PATH,
    "reconciliation");
  verifyRouteLiteral(cleanup, "WORKFLOW_CLEANUP_PATH", CLEANUP_PATH, "cleanup");

  const frozenProcess = Object.freeze({ argv: Object.freeze([]) });
  assert.equal(typeof vm.SourceTextModule, "function", "experimental_vm_modules_required");
  const context = vm.createContext({
    Buffer,
    process: frozenProcess,
    URL,
    console: Object.freeze({ log: sentinel("console_log") }),
  });
  const modules = new Map([
    ["node:crypto", syntheticModule(context, "node:crypto", { timingSafeEqual })],
    ["node:http", syntheticModule(context, "node:http", { createServer: sentinel("create_server") })],
    ["node:url", syntheticModule(context, "node:url", { pathToFileURL })],
    ["@temporalio/client", syntheticModule(context, "@temporalio/client", {
      Client: sentinel("temporal_client"), Connection: { connect: sentinel("temporal_connect") },
    })],
    ["@bluey/jobs-automation/managed-cloud-runtime", syntheticModule(context,
      "@bluey/jobs-automation/managed-cloud-runtime", {
        managedCloudRuntimeConfig: sentinel("runtime_config"),
      })],
    ["@bluey/jobs-automation/managed-cloud-runtime-client", syntheticModule(context,
      "@bluey/jobs-automation/managed-cloud-runtime-client", {
        ManagedCloudRuntimeApiClient: sentinel("runtime_client"),
        claimManagedCloudRuntimeInstance: sentinel("runtime_claim"),
        managedCloudReadyObservation: sentinel("runtime_ready"),
        runManagedCloudRuntimeHeartbeats: sentinel("runtime_heartbeats"),
      })],
    ["./gateway-service.js", syntheticModule(context, "gateway-service", {
      createGatewayService: sentinel("gateway_service"),
      WORKFLOW_COMMAND_PATH: COMMAND_PATH,
      WORKFLOW_COMMAND_RECONCILIATION_PATH: RECONCILIATION_PATH,
    })],
    ["./gateway-cleanup-service.js", syntheticModule(context, "gateway-cleanup-service", {
      createTemporalCleanupClient: sentinel("cleanup_client"),
      createWorkflowCleanupService: sentinel("cleanup_service"),
      WORKFLOW_CLEANUP_PATH: CLEANUP_PATH,
    })],
  ]);
  const stripped = stripTypeScriptTypes(gateway, { mode: "strip" });
  const module = new vm.SourceTextModule(stripped, {
    context,
    identifier: pathToFileURL(gatewayPath).href,
    initializeImportMeta(meta) { meta.url = pathToFileURL(gatewayPath).href; },
  });
  await module.link((specifier) => {
    const dependency = modules.get(specifier);
    if (!dependency) fail("unexpected_import");
    return dependency;
  });
  await module.evaluate();
  const handler = module.namespace.createGatewayRequestHandler;
  assert.equal(typeof handler, "function", "gateway_handler_export");
  return { handler, hasGatewayMode: typeof module.namespace.workflowGatewayMode === "function" };
}

function applicationHeaders(headers) {
  const out = {};
  for (const [name, value] of Object.entries(headers)) {
    const normalized = name.toLowerCase();
    if (["content-type", "cache-control", "x-content-type-options"].includes(normalized)) {
      assert.equal(typeof value, "string", "application_header_type");
      out[normalized] = value;
    }
  }
  assert.deepEqual(Object.keys(out).sort(), ["cache-control", "content-type", "x-content-type-options"]);
  return out;
}

async function invoke(handler, fixture) {
  assert(typeof fixture.method === "string" && typeof fixture.target === "string", "fixture_request");
  assert(Array.isArray(fixture.headers) && Array.isArray(fixture.chunks), "fixture_shape");
  const headers = Object.create(null);
  for (const pair of fixture.headers) {
    assert(Array.isArray(pair) && pair.length === 2 && typeof pair[0] === "string"
      && typeof pair[1] === "string" && pair[0] === pair[0].toLowerCase(), "fixture_header");
    assert.equal(headers[pair[0]], undefined, "fixture_duplicate_header");
    headers[pair[0]] = pair[1];
  }
  const request = Readable.from(fixture.chunks.map((chunk) => {
    assert.equal(typeof chunk, "string", "fixture_chunk");
    return Buffer.from(chunk, "utf8");
  }));
  request.method = fixture.method;
  request.url = fixture.target;
  request.headers = headers;
  let status;
  let responseHeaders;
  let ended = false;
  let bytes = "";
  const response = {
    writeHead(value, nextHeaders) {
      assert.equal(status, undefined, "response_write_head_once");
      status = value;
      responseHeaders = nextHeaders;
    },
    end(value = "") {
      assert.equal(ended, false, "response_end_once");
      ended = true;
      bytes += Buffer.isBuffer(value) ? value.toString("utf8") : String(value);
    },
  };
  await handler(request, response);
  assert(Number.isSafeInteger(status) && ended && responseHeaders, "response_complete");
  return { status, headers: applicationHeaders(responseHeaders), body: JSON.parse(bytes) };
}

function executor(route) {
  return async (received) => {
    if (received && typeof received === "object" && received.fixtureFailure === true) {
      throw new Error("fixture executor failure");
    }
    return { status: 202, body: { route, received } };
  };
}

function services(mode) {
  assert(["combined", "cleanup_only", "commands_only", "none"].includes(mode), "fixture_mode");
  const command = mode === "combined" || mode === "commands_only"
    ? { execute: executor("execute"), reconcile: executor("reconcile") } : undefined;
  const cleanup = mode === "combined" || mode === "cleanup_only"
    ? { executeCleanup: executor("cleanup") } : undefined;
  return { command, cleanup };
}

function responseFor(handler, fixture) {
  const { command, cleanup } = services(fixture.mode);
  return invoke(handler(TOKEN, command, cleanup, () => fixture.ready), fixture);
}

function jsonOfSize(size) {
  const prefix = Buffer.byteLength(JSON.stringify({ padding: "" }), "utf8");
  assert(Number.isSafeInteger(size) && size >= prefix, "fixture_json_size");
  const value = JSON.stringify({ padding: "x".repeat(size - prefix) });
  assert.equal(Buffer.byteLength(value, "utf8"), size, "fixture_json_size_exact");
  return value;
}

function request({ method = "POST", target = COMMAND_PATH, headers, chunks = ["{}"], ready = true,
  mode = "combined" } = {}) {
  return {
    method, target, headers: headers ?? [
      ["authorization", `Bearer ${TOKEN}`], ["content-type", "application/json"],
    ], chunks, ready, mode,
  };
}

function fixtureMatrix(hasGatewayMode) {
  const invalidHeaders = [["content-type", "application/json"]];
  const commandBoundary = jsonOfSize(16 * 1024);
  const cleanupBoundary = jsonOfSize(128 * 1024);
  const cases = [
    request({ method: "GET", target: "/healthz", headers: [], chunks: [], ready: true }),
    request({ method: "GET", target: "/healthz", headers: [], chunks: [], ready: false }),
    request({ headers: invalidHeaders }),
    request({ headers: [["authorization", `bearer ${TOKEN}`], ...invalidHeaders] }),
    request({ target: "/workflows/commands" }),
    request({ target: `${COMMAND_PATH}?raw=1` }),
    request({ target: `${COMMAND_PATH}#fragment` }),
    request({ method: "GET", target: CLEANUP_PATH }),
    request({ method: "GET", target: CLEANUP_PATH, ready: false }),
    request({ headers: [["authorization", `Bearer ${TOKEN}`], ["content-type", "text/plain"]] }),
    request({ headers: [["authorization", `Bearer ${TOKEN}`],
      ["content-type", "Application/JSON\t; charset=UTF-8"]] }),
    request({ chunks: ["{\"rés", "umé\":true}"], mode: "commands_only" }),
    request({ chunks: [] }),
    request({ chunks: ["{\"incomplete\":"] }),
    request({ chunks: [commandBoundary] }),
    request({ chunks: [jsonOfSize(16 * 1024 + 1).slice(0, -1), "}"] }),
    request({ chunks: [JSON.stringify({ schemaVersion: 2, fixtureFailure: true })] }),
    request({ chunks: [JSON.stringify({ schemaVersion: 3, fixtureFailure: true })] }),
    request({ target: RECONCILIATION_PATH, chunks: ["{}"] }),
    request({ target: CLEANUP_PATH, chunks: [cleanupBoundary] }),
    request({ target: CLEANUP_PATH, chunks: [jsonOfSize(128 * 1024 + 1)] }),
    request({ target: CLEANUP_PATH, ready: false }),
    request({ target: CLEANUP_PATH, mode: "commands_only" }),
    request({ target: CLEANUP_PATH, mode: "cleanup_only" }),
    request({ target: COMMAND_PATH, mode: "cleanup_only" }),
    request({ target: COMMAND_PATH, mode: "none" }),
  ];
  // Deliberately excluded: duplicate headers and invalid UTF-8.  Node's
  // IncomingMessage header normalization / UTF-8 replacement semantics are
  // not an assertion that Rust must accept those ambiguous wire forms.
  // This source export arrived with the explicit cleanup-only configuration.
  // Old retained gateway artifacts did not export it, so their reference matrix
  // excludes the mode rather than misrepresenting them as current parity.
  return hasGatewayMode ? cases : cases.filter((value) => ["combined", "commands_only"].includes(value.mode));
}

function parseRustResults(output, expected) {
  const lines = output.split("\n").filter((line) => line.length > 0);
  assert.equal(lines.length, expected, "rust_result_count");
  return lines.map((line) => {
    const parsed = JSON.parse(line);
    assert(parsed && typeof parsed === "object" && Number.isSafeInteger(parsed.status)
      && parsed.headers && typeof parsed.headers === "object" && parsed.body !== undefined,
    "rust_result_shape");
    return parsed;
  });
}

async function main() {
  const rustBinary = process.argv[2];
  assert(typeof rustBinary === "string" && rustBinary.length > 0, "usage_rust_fixture_binary");
  const fixturePath = exactRegular(rustBinary, "rust_fixture", 16 * 1024 * 1024);
  const gatewayPath = exactRegular(process.argv[3] ?? defaultGateway, "gateway_source");
  const { handler, hasGatewayMode } = await loadCurrentHandler(gatewayPath);
  const fixtures = fixtureMatrix(hasGatewayMode);
  const input = `${fixtures.map((value) => JSON.stringify(value)).join("\n")}\n`;
  assert(Buffer.byteLength(input, "utf8") <= MAX_INPUT_BYTES, "fixture_input_bound");
  const rust = spawnSync(fixturePath, [], {
    input, encoding: "utf8", timeout: 10_000, maxBuffer: MAX_OUTPUT_BYTES,
    env: { PATH: "/usr/bin:/bin", LANG: "C", LC_ALL: "C" },
  });
  if (rust.error || rust.status !== 0 || rust.signal !== null || typeof rust.stdout !== "string"
    || typeof rust.stderr !== "string" || Buffer.byteLength(rust.stdout, "utf8") > MAX_OUTPUT_BYTES
    || Buffer.byteLength(rust.stderr, "utf8") > MAX_OUTPUT_BYTES || rust.stderr.length !== 0) {
    fail("rust_fixture_terminal");
  }
  const rustResults = parseRustResults(rust.stdout, fixtures.length);
  const nodeResults = [];
  for (const fixture of fixtures) nodeResults.push(await responseFor(handler, fixture));
  for (let index = 0; index < fixtures.length; index += 1) {
    const rustResult = rustResults[index];
    const nodeResult = nodeResults[index];
    assert.equal(rustResult.status, nodeResult.status, `gateway_status_case_${index + 1}`);
    assert.deepEqual(rustResult.headers, nodeResult.headers, `gateway_headers_case_${index + 1}`);
    if (!isDeepStrictEqual(rustResult.body, nodeResult.body)) fail(`response_body_case_${index + 1}`);
  }
  process.stdout.write(`${JSON.stringify({ schema: "bluey-jobs-node-gateway-parity-v1",
    gateway: gatewayPath, cases: fixtures.length, hasGatewayMode })}\n`);
}

await main();
