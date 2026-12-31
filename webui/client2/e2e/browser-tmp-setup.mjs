//! Playwright `globalSetup`: makes the browser's temp directory for this
//! run. See `BROWSER_TMP` in `harness.mjs` for why the browser runs with
//! a `TMPDIR` of its own.

import { makeBrowserTmp } from "./harness.mjs";

export default function globalSetup() {
  makeBrowserTmp();
}
