/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at http://mozilla.org/MPL/2.0/. */

/**
 * The console client is shared with the other Firefox Enterprise products and
 * lives in third_party/fxe-cc: a Rust core, and this Desktop client on top of
 * its bindings.
 */
export {
  ConsoleClient,
  CONSOLE_ADDRESS_PREF,
  CONSOLE_ADDRESS_PLACEHOLDER,
} from "moz-src:///third_party/fxe-cc/clients/desktop/ConsoleClient.sys.mjs";
