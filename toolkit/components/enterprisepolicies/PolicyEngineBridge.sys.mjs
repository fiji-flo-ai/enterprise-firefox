/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at http://mozilla.org/MPL/2.0/. */

import {
  EngineStatus,
  PolicyEngine,
  PolicyEvent,
  PolicyHandler,
  PolicyListener,
  PolicyProvider,
  PolicySpec,
  ProviderPolicies,
} from "moz-src:///toolkit/components/uniffi-bindgen-gecko-js/components/generated/RustEnterprisePolicies.sys.mjs";

const lazy = {};

ChromeUtils.defineESModuleGetters(lazy, {
  PolicyFailures: "resource://gre/modules/PoliciesHelpers.sys.mjs",
});

const STATUSES = {
  [EngineStatus.INACTIVE]: Ci.nsIEnterprisePolicies.INACTIVE,
  [EngineStatus.ACTIVE]: Ci.nsIEnterprisePolicies.ACTIVE,
  [EngineStatus.FAILED]: Ci.nsIEnterprisePolicies.FAILED,
};

/**
 * Connects the Rust policy engine, which decides what policies apply and when,
 * to the policy providers and implementations in JS.
 */
export class PolicyEngineBridge {
  #engine = PolicyEngine.init();
  #manager;
  #impls;
  #schema;
  #log;

  // Parsed parameters by policy name. The ones that were validated last are not
  // necessarily in effect, and callbacks can also run for policies that are not
  // configured.
  #validatedParams = {};
  #callbackParams = {};
  #removedParams = {};

  /**
   * @param {EnterprisePoliciesManager} manager
   * @param {object} options
   * @param {object[]} options.providers
   *   Objects with `policies`, `userPolicies` and `failed` properties, in
   *   increasing order of precedence.
   * @param {object} options.impls
   *   The policy implementations by policy name.
   * @param {object} options.schema
   *   The schema of all policies.
   * @param {string[]} options.phases
   *   The names of the implementations' methods that apply a policy.
   * @param {ConsoleInstance} options.log
   */
  constructor(manager, { providers, impls, schema, phases, log }) {
    this.#manager = manager;
    this.#impls = impls;
    this.#schema = schema;
    this.#log = log;

    for (const provider of providers) {
      this.#engine.registerProvider(
        Object.assign(new PolicyProvider(), {
          read: () => readProvider(provider),
        })
      );
    }
    this.#engine.registerPolicies(
      Object.entries(impls).map(
        ([name, impl]) =>
          new PolicySpec({
            name,
            phases: phases.filter(phase => impl[phase]),
            restartRequired: !!schema.properties[name]?.["x-restart-required"],
          })
      ),
      Object.assign(new PolicyHandler(), {
        validate: (name, value) => this.#validate(name, JSON.parse(value)),
        apply: (name, _value, phase) =>
          this.#runCallback(name, phase, this.#callbackParams[name]),
        remove: name =>
          this.#runCallback(name, "onRemove", this.#removedParams[name]),
      })
    );
    this.#engine.addListener(
      Object.assign(new PolicyListener(), {
        onEvent: event => this.#onEvent(event),
      })
    );
  }

  /**
   * Read the policies of all providers, without applying them.
   *
   * @returns {number} an nsIEnterprisePolicies status
   */
  load() {
    return STATUSES[this.#engine.load()];
  }

  /**
   * @returns {object} what the providers supplied, before validation
   */
  get configuredPolicies() {
    return JSON.parse(this.#engine.configuredPolicies());
  }

  /**
   * Validate the loaded policies and schedule their callbacks.
   */
  activate() {
    this.#engine.activate();
  }

  /**
   * Schedule the callbacks of a policy that is not configured. If it is, they are
   * scheduled already, and only their parameters are replaced.
   *
   * @param {string} name
   * @param {object} [params]
   */
  schedule(name, params) {
    const isScheduled = name in this.#callbackParams;
    this.#callbackParams[name] = params;
    if (!isScheduled) {
      this.#engine.schedule(name);
    }
  }

  /**
   * Run the callbacks that are scheduled for a phase.
   *
   * @param {string} phase
   */
  enterPhase(phase) {
    this.#engine.enterPhase(phase);
  }

  /**
   * Load the policies again and apply what changed. This does nothing unless
   * the engine was built with support for live updates.
   *
   * @returns {number} an nsIEnterprisePolicies status
   */
  update() {
    return STATUSES[this.#engine.update()];
  }

  /**
   * This must be called before shutdown, because the engine keeps the callbacks
   * alive and UniFFI treats that as a leak.
   */
  destroy() {
    this.#engine.reset();
  }

  #validate(name, params) {
    try {
      this.#validatedParams[name] = this.#manager._parsePolicyParams(
        name,
        params
      );
      return null;
    } catch (ex) {
      return ex.message;
    }
  }

  #runCallback(name, timing, params) {
    try {
      const result = this.#impls[name][timing]?.(this.#manager, params);
      // An async callback rejects long after it returned, so its failure
      // can only be recorded when it happens.
      if (typeof result?.then == "function") {
        this.#manager._pendingCallbacks.push(
          result.then(null, ex =>
            this.#manager._reportCallbackFailure(name, timing, ex)
          )
        );
      }
      return null;
    } catch (ex) {
      this.#manager._reportCallbackFailure(name, timing, ex);
      return `${ex}`;
    }
  }

  #onEvent(event) {
    const { name } = event;
    switch (event.constructor) {
      case PolicyEvent.Ignored:
        this.#log.warn(`Ignoring user policy: ${name}`);
        break;
      case PolicyEvent.Unsupported:
        if (name in this.#schema.properties) {
          // This means there is an entry in the schema, but no implementation.
          // We only do this when we deprecate policies.
          this.#log.info(`${name} has been deprecated.`);
        } else {
          this.#manager._reportPolicyError(name, `Unknown policy: ${name}`);
        }
        break;
      case PolicyEvent.Rejected:
        this.#manager._reportPolicyError(name, event.reason);
        break;
      case PolicyEvent.Activated:
        this.#log.debug(`Activating policy ${name}.`);
        this.#manager._parsedPolicies[name] = this.#validatedParams[name];
        this.#callbackParams[name] = this.#validatedParams[name];
        lazy.PolicyFailures.clear(name);
        break;
      case PolicyEvent.Removed:
        this.#log.debug(`Removing policy ${name}.`);
        this.#removedParams[name] = this.#manager._parsedPolicies[name];
        delete this.#manager._parsedPolicies[name];
        delete this.#callbackParams[name];
        lazy.PolicyFailures.clear(name);
        break;
      case PolicyEvent.RestartRequired:
        this.#log.warn(
          `Policy ${name} requires a restart; the change will not be applied before the next restart.`
        );
        break;
    }
  }
}

function readProvider({ policies, userPolicies, failed }) {
  return new ProviderPolicies({
    policies: policies ? JSON.stringify(policies) : null,
    userPolicies: userPolicies ? JSON.stringify(userPolicies) : null,
    failed,
  });
}
