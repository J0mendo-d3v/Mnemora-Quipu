#!/usr/bin/env node
// Published executable (bin: mnemora-quipu-mcp). The package ships plain ESM in
// src/, so this launcher is the whole "dist" artefact: no build step, one MCP
// stdio server over the same daemon client the pi extension uses.

import { startStdio } from "../src/mcp.js";

startStdio();
