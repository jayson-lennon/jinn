//! Playwright `globalTeardown`: removes the browser's temp directory for
//! this run, whatever way the run ended. Best-effort — a directory left
//! behind is reported by `just test-residue`, never silently kept.

import { removeBrowserTmp } from "./harness.mjs";

export default function globalTeardown() {
  removeBrowserTmp();
}
