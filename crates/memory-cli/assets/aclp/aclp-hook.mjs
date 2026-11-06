#!/usr/bin/env node
// @superaligned/aclp-harness 0.1.0 from context-server-protocol 1389f3f3681bf618a9b7b6f7bed571319cef96db; vendored by memory with local patch, do not edit
// Memory local patch: selective-native-provider-filter-v1; source scripts/aclp/memory-provider-filter.mjs; regenerate node scripts/aclp/vendor-hook.mjs
import { existsSync, readFileSync, writeSync } from "node:fs";
import { isAbsolute, join } from "node:path";
import { parseArgs } from "node:util";
import { createHash, randomUUID } from "node:crypto";
import { spawn } from "node:child_process";
import { homedir } from "node:os";
//#region ../host/src/bounded-disposition.ts
async function boundedDisposition(promise, milliseconds, fallback) {
	let timer;
	try {
		return await Promise.race([promise, new Promise((resolve) => {
			timer = setTimeout(() => resolve(fallback), milliseconds);
		})]);
	} finally {
		if (timer) clearTimeout(timer);
	}
}
//#endregion
//#region ../../node_modules/.pnpm/zod@4.6.7/node_modules/zod/v4/core/util.js
function getEnumValues(entries) {
	const numericValues = Object.values(entries).filter((v) => typeof v === "number");
	return Object.entries(entries).filter(([k, _]) => numericValues.indexOf(+k) === -1).map(([_, v]) => v);
}
function joinValues(array, separator = "|") {
	return array.map((val) => stringifyPrimitive(val)).join(separator);
}
function jsonStringifyReplacer(_, value) {
	if (typeof value === "bigint") return value.toString();
	return value;
}
var Cached = class {
	constructor(getter) {
		this._getter = getter;
		this._value = void 0;
	}
	get value() {
		const getter = this._getter;
		if (getter !== void 0) {
			this._value = getter();
			this._getter = void 0;
		}
		return this._value;
	}
};
function cached(getter) {
	return new Cached(getter);
}
function nullish(input) {
	return input === null || input === void 0;
}
function cleanRegex(source) {
	const start = source.startsWith("^") ? 1 : 0;
	const end = source.endsWith("$") ? source.length - 1 : source.length;
	return source.slice(start, end);
}
function floatSafeRemainder(val, step) {
	const ratio = val / step;
	const roundedRatio = Math.round(ratio);
	const tolerance = 4 * Number.EPSILON * Math.max(Math.abs(ratio), 1);
	if (Math.abs(ratio - roundedRatio) < tolerance) return 0;
	return ratio - roundedRatio;
}
function assignProp(target, prop, value) {
	Object.defineProperty(target, prop, {
		value,
		writable: true,
		enumerable: true,
		configurable: true
	});
}
/**
* Whichever object a def's `shape` currently answers from: the one the caller passed until the first read, the frozen copy after it.
*
* Its keys and descriptors read without invoking anything, which is what lets a discriminated union check its discriminator, and the cycle walk read a shape, without resolving a getter that references the schema being constructed. A def that answers `shape` from an accessor of its own has none.
*/
function rawShape(def) {
	const desc = Object.getOwnPropertyDescriptor(def, "shape");
	return desc?.get ? desc.get.raw : desc?.value;
}
function sourceShape(schema) {
	return rawShape(schema._zod.def) ?? schema._zod.def.shape;
}
function deferProp(target, key, getter) {
	Object.defineProperty(target, key, {
		get() {
			const value = getter();
			assignProp(this, key, value);
			return value;
		},
		enumerable: true,
		configurable: true
	});
}
function putProp(target, key, value) {
	if (key in target) assignProp(target, key, value);
	else target[key] = value;
}
/**
* Copies `keys` of `source`'s shape onto `target`, each value passed through `wrap`.
*
* A key the source has resolved is copied through now, so the derived shape states it outright and nothing has to resolve it to learn what it holds. A key the source still defers stays deferred, and reads back through the source's own `shape`, so it resolves once and both shapes get that one schema.
*/
function mirrorShape(target, source, keys, wrap) {
	const raw = sourceShape(source);
	for (const key of keys) {
		const desc = Object.getOwnPropertyDescriptor(raw, key);
		if (!desc.enumerable) continue;
		if (desc.get) deferProp(target, key, () => {
			const value = source._zod.def.shape[key];
			return wrap ? wrap(value, key) : value;
		});
		else putProp(target, key, wrap ? wrap(desc.value, key) : desc.value);
	}
}
function mirrorProps(target, source) {
	for (const key of Reflect.ownKeys(source)) {
		const desc = Object.getOwnPropertyDescriptor(source, key);
		if (!desc.enumerable) continue;
		if (desc.get) deferProp(target, key, () => source[key]);
		else putProp(target, key, desc.value);
	}
}
function mergeDefs(...defs) {
	const mergedDescriptors = {};
	for (const def of defs) {
		const descriptors = Object.getOwnPropertyDescriptors(def);
		Object.assign(mergedDescriptors, descriptors);
	}
	return Object.defineProperties({}, mergedDescriptors);
}
function esc(str) {
	return JSON.stringify(str);
}
function slugify(input) {
	return input.toLowerCase().trim().replace(/[^\w\s-]/g, "").replace(/[\s_-]+/g, "-").replace(/^-+|-+$/g, "");
}
const captureStackTrace = "captureStackTrace" in Error ? Error.captureStackTrace : (..._args) => {};
function isObject(data) {
	return typeof data === "object" && data !== null && !Array.isArray(data);
}
const allowsEval = /* @__PURE__*/ cached(() => {
	if (globalConfig.jitless) return false;
	if (typeof navigator !== "undefined" && navigator?.userAgent?.includes("Cloudflare")) return false;
	try {
		new Function("");
		return true;
	} catch (_) {
		return false;
	}
});
function isPlainObject(o) {
	if (isObject(o) === false) return false;
	const ctor = o.constructor;
	if (ctor === void 0) return true;
	if (typeof ctor !== "function") return true;
	const prot = ctor.prototype;
	if (isObject(prot) === false) return false;
	if (Object.prototype.hasOwnProperty.call(prot, "isPrototypeOf") === false) return false;
	return true;
}
function shallowClone(o) {
	if (isPlainObject(o)) return { ...o };
	if (Array.isArray(o)) return [...o];
	if (o instanceof Map) return new Map(o);
	if (o instanceof Set) return new Set(o);
	return o;
}
const propertyKeyTypes = /* @__PURE__*/ new Set([
	"string",
	"number",
	"symbol"
]);
function escapeRegex(str) {
	return str.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}
function clone(inst, def, params) {
	const cl = new inst._zod.constr(def ?? inst._zod.def);
	if (!def || params?.parent) cl._zod.parent = inst;
	return cl;
}
function normalizeParams(_params) {
	const params = _params;
	if (!params) return {};
	if (typeof params === "string") return { error: () => params };
	if (params?.message !== void 0) {
		if (params?.error !== void 0) throw new Error("Cannot specify both `message` and `error` params");
		params.error = params.message;
	}
	delete params.message;
	if (typeof params.error === "string") return {
		...params,
		error: () => params.error
	};
	return params;
}
function stringifyPrimitive(value) {
	if (typeof value === "bigint") return value.toString() + "n";
	if (typeof value === "string") return `"${value}"`;
	return `${value}`;
}
function optionalKeys(shape) {
	return Object.keys(shape).filter((k) => {
		return shape[k]._zod.optin !== void 0 && shape[k]._zod.optout === "optional";
	});
}
const NUMBER_FORMAT_RANGES = /*@__PURE__*/ (() => ({
	safeint: [Number.MIN_SAFE_INTEGER, Number.MAX_SAFE_INTEGER],
	int32: [-2147483648, 2147483647],
	uint32: [0, 4294967295],
	float32: [-34028234663852886e22, 34028234663852886e22],
	float64: [-Number.MAX_VALUE, Number.MAX_VALUE]
}))();
const BIGINT_FORMAT_RANGES = {
	int64: [/* @__PURE__*/ BigInt("-9223372036854775808"), /* @__PURE__*/ BigInt("9223372036854775807")],
	uint64: [/* @__PURE__*/ BigInt(0), /* @__PURE__*/ BigInt("18446744073709551615")]
};
function pick(schema, mask) {
	const currDef = schema._zod.def;
	const checks = currDef.checks;
	if (checks && checks.length > 0) throw new Error(".pick() cannot be used on object schemas containing refinements");
	const newShape = {};
	mirrorShape(newShape, schema, maskedKeys(schema, mask));
	return clone(schema, mergeDefs(currDef, {
		shape: newShape,
		checks: []
	}));
}
function maskedKeys(schema, mask) {
	const raw = sourceShape(schema);
	const keys = [];
	for (const key of Reflect.ownKeys(mask)) {
		if (!Object.getOwnPropertyDescriptor(raw, key)?.enumerable) throw new Error(`Unrecognized key: "${String(key)}"`);
		if (mask[key]) keys.push(key);
	}
	return keys;
}
function omit(schema, mask) {
	const currDef = schema._zod.def;
	const checks = currDef.checks;
	if (checks && checks.length > 0) throw new Error(".omit() cannot be used on object schemas containing refinements");
	const omitted = new Set(maskedKeys(schema, mask));
	const newShape = {};
	mirrorShape(newShape, schema, Reflect.ownKeys(sourceShape(schema)).filter((key) => !omitted.has(key)));
	return clone(schema, mergeDefs(currDef, {
		shape: newShape,
		checks: []
	}));
}
function extend(schema, shape) {
	if (!isPlainObject(shape)) throw new Error("Invalid input to extend: expected a plain object");
	const checks = schema._zod.def.checks;
	if (checks && checks.length > 0) {
		const existingShape = sourceShape(schema);
		for (const key of Reflect.ownKeys(shape)) if (Object.getOwnPropertyDescriptor(existingShape, key) !== void 0) throw new Error("Cannot overwrite keys on object schemas containing refinements. Use `.safeExtend()` instead.");
	}
	return clone(schema, mergeDefs(schema._zod.def, { shape: extended(schema, shape) }));
}
function extended(schema, shape) {
	const newShape = {};
	mirrorShape(newShape, schema, Reflect.ownKeys(sourceShape(schema)));
	mirrorProps(newShape, shape);
	return newShape;
}
function safeExtend(schema, shape) {
	if (!isPlainObject(shape)) throw new Error("Invalid input to safeExtend: expected a plain object");
	return clone(schema, mergeDefs(schema._zod.def, { shape: extended(schema, shape) }));
}
function merge(a, b) {
	if (!b?._zod?.def) throw new Error("Invalid input to merge: expected an object schema. To merge a plain shape, use `.extend()`.");
	if (a._zod.def.checks?.length) throw new Error(".merge() cannot be used on object schemas containing refinements. Use .safeExtend() instead.");
	const newShape = {};
	mirrorShape(newShape, a, Reflect.ownKeys(sourceShape(a)));
	mirrorShape(newShape, b, Reflect.ownKeys(sourceShape(b)));
	return clone(a, mergeDefs(a._zod.def, {
		shape: newShape,
		get catchall() {
			return b._zod.def.catchall;
		},
		checks: b._zod.def.checks ?? []
	}));
}
function partial(Class, schema, mask, name = "partial") {
	const checks = schema._zod.def.checks;
	if (checks && checks.length > 0) throw new Error(`.${name}() cannot be used on object schemas containing refinements`);
	const selected = mask ? new Set(maskedKeys(schema, mask)) : void 0;
	const newShape = {};
	mirrorShape(newShape, schema, Reflect.ownKeys(sourceShape(schema)), Class && ((value, key) => selected && !selected.has(key) ? value : new Class({
		type: "optional",
		innerType: value
	})));
	return clone(schema, mergeDefs(schema._zod.def, {
		shape: newShape,
		checks: []
	}));
}
function required(Class, schema, mask) {
	const selected = mask ? new Set(maskedKeys(schema, mask)) : void 0;
	const newShape = {};
	mirrorShape(newShape, schema, Reflect.ownKeys(sourceShape(schema)), (value, key) => selected && !selected.has(key) ? value : new Class({
		type: "nonoptional",
		innerType: value
	}));
	return clone(schema, mergeDefs(schema._zod.def, { shape: newShape }));
}
function aborted(x, startIndex = 0) {
	if (x.aborted === true) return true;
	for (let i = startIndex; i < x.issues.length; i++) if (x.issues[i]?.continue !== true) return true;
	return false;
}
function explicitlyAborted(x, startIndex = 0) {
	if (x.aborted === true) return true;
	for (let i = startIndex; i < x.issues.length; i++) if (x.issues[i]?.continue === false) return true;
	return false;
}
function prefixIssues(path, issues) {
	return issues.map((iss) => {
		var _a;
		(_a = iss).path ?? (_a.path = []);
		iss.path.unshift(path);
		return iss;
	});
}
function unwrapMessage(message) {
	return typeof message === "string" ? message : message?.message;
}
/** The leading size checks of `defChecks` that set an upper bound, each paired with it. */
function sizeCaps(defChecks) {
	const caps = [];
	for (const ch of defChecks ?? []) {
		const d = ch._zod.def;
		if (!/_(length|size)$|_equals$/.test(d.check)) break;
		const max = d.maximum ?? d.length ?? d.size;
		if (max >= 0) caps.push([max, ch]);
	}
	return caps;
}
function attachSchema(issues, start, inst) {
	var _a;
	for (let i = start; i < issues.length; i++) (_a = issues[i]).schema ?? (_a.schema = inst);
}
function finalizeIssue(iss, ctx, config) {
	var _a;
	const traits = iss.inst?._zod?.traits;
	if (traits?.has("$ZodType")) {
		if (traits.has("$ZodCheck")) (_a = iss).schema ?? (_a.schema = iss.inst);
		else iss.schema = iss.inst;
	}
	const schemaError = iss.schema !== iss.inst ? iss.schema?._zod.def?.error : void 0;
	const message = iss.message ? iss.message : unwrapMessage(iss.inst?._zod.def?.error?.(iss)) ?? unwrapMessage(schemaError?.(iss)) ?? unwrapMessage(ctx?.error?.(iss)) ?? unwrapMessage(config.customError?.(iss)) ?? unwrapMessage(config.localeError?.(iss)) ?? "Invalid input";
	const full = {};
	for (const k of Object.keys(iss)) {
		if (k === "inst" || k === "schema" || k === "continue" || k === "input" || k === "__proto__") continue;
		full[k] = iss[k];
	}
	full.path ?? (full.path = []);
	full.message = message;
	if (ctx?.reportInput) full.input = iss.input;
	return full;
}
const highSurrogate = /[\uD800-\uDBFF]/;
function codePointLength(str) {
	const units = str.length;
	if (!highSurrogate.test(str)) return units;
	let count = units;
	for (let i = 0; i < units - 1; i++) if ((str.charCodeAt(i) & 64512) === 55296 && (str.charCodeAt(i + 1) & 64512) === 56320) {
		count--;
		i++;
	}
	return count;
}
function getLengthableOrigin(input) {
	if (Array.isArray(input)) return "array";
	if (typeof input === "string") return "string";
	return "unknown";
}
function parsedType(data) {
	const t = typeof data;
	switch (t) {
		case "number": return Number.isNaN(data) ? "nan" : "number";
		case "object": {
			if (data === null) return "null";
			if (Array.isArray(data)) return "array";
			const obj = data;
			if (obj && Object.getPrototypeOf(obj) !== Object.prototype && "constructor" in obj && obj.constructor) return obj.constructor.name;
		}
	}
	return t;
}
function issue(...args) {
	const [iss, input, inst] = args;
	if (typeof iss === "string") return {
		message: iss,
		code: "custom",
		input,
		inst
	};
	return { ...iss };
}
/**
* Installs a trait's members on its prototype. Each value builds that member for the instance on first read; the built value shadows the accessor as an own property, so a detached `const { parse } = schema` keeps working.
*
* Call this from a `proto` initializer, which runs once per prototype — never per instance.
*/
function members(proto, table) {
	for (const key in table) {
		const desc = Object.getOwnPropertyDescriptor(table, key);
		if (desc.get) Object.defineProperty(proto, key, {
			...desc,
			enumerable: false
		});
		else defineBound(proto, key, desc.value);
	}
}
/** Shadows a prototype member with an own value, so a getter that builds from the instance runs once. */
function own(inst, key, value, enumerable = true) {
	Object.defineProperty(inst, key, {
		configurable: true,
		writable: true,
		enumerable,
		value
	});
	return value;
}
/** Like {@link own}, for a member that was never an own data property and has to stay out of `Object.keys`. */
function hide(inst, key, value) {
	return own(inst, key, value, false);
}
/** Adds members a table derives from the instance: each builds on first read and shadows as own data, and assignment shadows the same way, as when these were own properties. */
/* @__NO_SIDE_EFFECTS__ */
function derived(computes, table) {
	for (const key in computes) {
		const compute = computes[key];
		Object.defineProperty(table, key, {
			configurable: true,
			enumerable: true,
			get() {
				return own(this, key, compute(this));
			},
			set(value) {
				own(this, key, value);
			}
		});
	}
	return table;
}
function defineBound(proto, key, fn) {
	Object.defineProperty(proto, key, {
		configurable: true,
		get() {
			return this == null ? fn : own(this, key, fn.bind(this));
		},
		set(value) {
			own(this, key, value);
		}
	});
}
/** Returns the prototype to install on, or `undefined` if this group is already installed on it. */
function claim(inst, sentinel) {
	const proto = Object.getPrototypeOf(inst);
	return sentinel in proto ? void 0 : proto;
}
let installing;
let broke = false;
const breaker = {
	configurable: true,
	get() {
		broke = true;
	}
};
/**
* Installs a lazily-derived internal on the `_zod` prototype of `inst`'s
* constructor, computed from the internals object itself and cached there on
* first read. One accessor per constructor rather than one per instance.
*/
function defineLazyInternal(inst, key, compute) {
	const proto = Object.getPrototypeOf(inst._zod);
	if (key in proto && installing !== inst._zod) {
		installing = void 0;
		return;
	}
	installing = inst._zod;
	Object.defineProperty(proto, key, {
		configurable: true,
		get() {
			Object.defineProperty(this, key, breaker);
			const outer = broke;
			broke = false;
			try {
				const value = compute(this);
				if (broke) delete this[key];
				else Object.defineProperty(this, key, {
					configurable: true,
					writable: true,
					value
				});
				broke = broke || outer;
				return value;
			} catch (err) {
				delete this[key];
				broke = broke || outer;
				throw err;
			}
		},
		set(value) {
			Object.defineProperty(this, key, {
				configurable: true,
				writable: true,
				value
			});
		}
	});
}
/**
* Installs `key` on `inst`'s prototype, computed by `make` on first read and cached there as an own
* data property. One accessor per constructor rather than one per instance, because an own accessor
* puts every instance after the first into v8 dictionary mode. The key doubles as the sentinel.
*/
function installLazyProp(inst, key, make, enumerable) {
	const proto = claim(inst, key);
	if (!proto) return;
	Object.defineProperty(proto, key, {
		configurable: true,
		get() {
			const desc = {
				configurable: true,
				writable: true,
				enumerable,
				value: void 0
			};
			Object.defineProperty(this, key, desc);
			desc.value = make(this);
			Object.defineProperty(this, key, desc);
			return desc.value;
		},
		set(value) {
			Object.defineProperty(this, key, {
				configurable: true,
				writable: true,
				enumerable,
				value
			});
		}
	});
}
/** Marks the thunk `_catch` synthesises for a constant catch value. `Function.length` cannot tell that thunk from a user callback — rest and defaulted parameters both report arity 0 — and a user callback reads `ctx.error`, whose issues only finalize correctly against the caller's per-parse error map. Provenance can say what arity cannot. A plain string key rather than `Symbol.for`, whose call at module scope no bundler can prove pure — the same shape that anchored `urlCanParse` into every build. */
const CONSTANT_CATCH = "~constantCatch";
/** Wraps a constant catch value in a thunk tagged with {@link CONSTANT_CATCH}. */
function constantCatch(value) {
	const fn = () => value;
	fn[CONSTANT_CATCH] = true;
	return fn;
}
//#endregion
//#region ../../node_modules/.pnpm/zod@4.6.7/node_modules/zod/v4/core/core.js
var _a$1;
const _zodDesc = {
	value: void 0,
	enumerable: false
};
let _E = "captureStackTrace" in Error ? Error : null;
function newError(Definition) {
	const E = _E;
	if (E) {
		const saved = E.stackTraceLimit;
		if (typeof saved === "number") {
			try {
				E.stackTraceLimit = 0;
			} catch {
				_E = null;
				return new Definition();
			}
			try {
				return new Definition();
			} finally {
				E.stackTraceLimit = saved;
			}
		}
	}
	return new Definition();
}
/* @__NO_SIDE_EFFECTS__ */
function $constructor(name, initializer, proto, params) {
	const zodProto = {};
	function Internals(def) {
		this.def = def;
		this.constr = _;
		this.traits = /* @__PURE__ */ new Set();
	}
	Internals.prototype = zodProto;
	const protoMembers = proto;
	const initialized = protoMembers && /* @__PURE__ */ new WeakSet();
	function init(inst, def) {
		if (!inst._zod) {
			_zodDesc.value = new Internals(def);
			try {
				Object.defineProperty(inst, "_zod", _zodDesc);
			} finally {
				_zodDesc.value = void 0;
			}
		} else if (inst._zod.traits.has(name)) return;
		inst._zod.traits.add(name);
		initializer(inst, def);
		if (initialized) {
			const own = Object.getPrototypeOf(inst);
			const ctorProto = inst._zod.constr.prototype;
			let up = own;
			while (up && up !== ctorProto) up = Object.getPrototypeOf(up);
			const target = up ?? own;
			if (!initialized.has(target)) {
				initialized.add(target);
				members(target, protoMembers);
			}
		}
		const proto = _.prototype;
		for (const k in proto) {
			if (!Object.prototype.hasOwnProperty.call(proto, k)) continue;
			if (!(k in inst)) inst[k] = proto[k].bind(inst);
		}
	}
	const Parent = params?.Parent ?? Object;
	class Definition extends Parent {}
	Object.defineProperty(Definition, "name", { value: name });
	function _(def) {
		const inst = params?.Parent ? newError(Definition) : this;
		init(inst, def);
		const deferred = inst._zod.deferred;
		if (deferred) {
			for (const fn of deferred) fn();
			inst._zod.deferred = void 0;
		}
		const pp = globalThis.__zod_globalConfig?.postProcessor;
		if (pp) pp(inst);
		return inst;
	}
	Object.defineProperty(_, "init", { value: init });
	Object.defineProperty(_, Symbol.hasInstance, { value: (inst) => {
		if (params?.Parent && inst instanceof params.Parent) return true;
		return inst?._zod?.traits?.has(name);
	} });
	Object.defineProperty(_, "name", { value: name });
	return _;
}
var $ZodAsyncError = class extends Error {
	constructor() {
		super(`Encountered Promise during synchronous parse. Use .parseAsync() instead.`);
	}
};
var $ZodEncodeError = class extends Error {
	constructor(name) {
		super(`Encountered unidirectional transform during encode: ${name}`);
		this.name = "ZodEncodeError";
	}
};
(_a$1 = globalThis).__zod_globalConfig ?? (_a$1.__zod_globalConfig = {});
const globalConfig = globalThis.__zod_globalConfig;
function config(newConfig) {
	if (newConfig) Object.assign(globalConfig, newConfig);
	return globalConfig;
}
//#endregion
//#region ../../node_modules/.pnpm/zod@4.6.7/node_modules/zod/v4/core/errors.js
function _getMessage() {
	const internals = this._zod;
	internals.message ?? (internals.message = JSON.stringify(internals.def, jsonStringifyReplacer, 2));
	return internals.message;
}
function _setMessage(value) {
	this._zod.message = value;
}
const _messageDesc = {
	get: _getMessage,
	set: _setMessage,
	enumerable: true,
	configurable: true
};
const _issuesDesc = {
	value: void 0,
	enumerable: false
};
const _installedToString = /* @__PURE__ */ new WeakSet([Object.prototype, Error.prototype]);
const initializer$1 = (inst, def) => {
	inst.name = "$ZodError";
	_issuesDesc.value = def;
	Object.defineProperty(inst, "issues", _issuesDesc);
	_issuesDesc.value = void 0;
	Object.defineProperty(inst, "message", _messageDesc);
	const proto = Object.getPrototypeOf(inst);
	if (!_installedToString.has(proto)) {
		_installedToString.add(proto);
		Object.defineProperty(proto, "toString", {
			configurable: true,
			enumerable: false,
			get() {
				const value = () => this.message;
				Object.defineProperty(this, "toString", {
					value,
					configurable: true,
					writable: true
				});
				return value;
			},
			set(value) {
				Object.defineProperty(this, "toString", {
					value,
					configurable: true,
					writable: true
				});
			}
		});
	}
};
const $ZodError = /* @__PURE__ */ $constructor("$ZodError", initializer$1);
/** Get-or-create `obj[key]` as an own data property. A path segment naming an inherited member
* ("toString", "constructor") would otherwise read through to the prototype, and assigning
* "__proto__" would hit the setter instead of creating a key. */
function node(obj, key, make) {
	if (!Object.prototype.hasOwnProperty.call(obj, key)) {
		if (key === "__proto__") Object.defineProperty(obj, key, {
			value: make(),
			writable: true,
			enumerable: true,
			configurable: true
		});
		else obj[key] = make();
	}
	return obj[key];
}
function flattenError(error, mapper = (issue) => issue.message) {
	const fieldErrors = {};
	const formErrors = [];
	for (const sub of error.issues) if (sub.path.length > 0) node(fieldErrors, sub.path[0], () => []).push(mapper(sub));
	else formErrors.push(mapper(sub));
	return {
		formErrors,
		fieldErrors
	};
}
function formatError(error, mapper = (issue) => issue.message) {
	const fieldErrors = { _errors: [] };
	const processError = (error, path = []) => {
		for (const issue of error.issues) if (issue.code === "invalid_union" && issue.errors.length) issue.errors.map((issues) => processError({ issues }, [...path, ...issue.path]));
		else if (issue.code === "invalid_key") processError({ issues: issue.issues }, [...path, ...issue.path]);
		else if (issue.code === "invalid_element") processError({ issues: issue.issues }, [...path, ...issue.path]);
		else {
			const fullpath = [...path, ...issue.path];
			if (fullpath.length === 0) fieldErrors._errors.push(mapper(issue));
			else {
				let curr = fieldErrors;
				let i = 0;
				while (i < fullpath.length) {
					const el = fullpath[i];
					const terminal = i === fullpath.length - 1;
					if (el === "_errors") {
						if (terminal) curr._errors.push(mapper(issue));
						i++;
						continue;
					}
					if (!Object.prototype.hasOwnProperty.call(curr, el)) Object.defineProperty(curr, el, {
						value: { _errors: [] },
						enumerable: true,
						writable: true,
						configurable: true
					});
					const node = curr[el];
					if (terminal) node._errors.push(mapper(issue));
					curr = node;
					i++;
				}
			}
		}
	};
	processError(error);
	return fieldErrors;
}
//#endregion
//#region ../../node_modules/.pnpm/zod@4.6.7/node_modules/zod/v4/core/parse.js
function finalizeParams(callee, params) {
	return {
		callee: params?.callee ?? callee,
		Err: params?.Err
	};
}
const _parse = (_Err) => {
	const fn = (schema, value, _ctx, _params) => {
		const ctx = _ctx ? {
			..._ctx,
			async: false
		} : { async: false };
		const result = schema._zod.run({
			value,
			issues: []
		}, ctx);
		if (result instanceof Promise) throw new $ZodAsyncError();
		if (result.issues.length) {
			const e = new ((_params?.Err) ?? _Err)(result.issues.map((iss) => finalizeIssue(iss, ctx, config())));
			captureStackTrace(e, _params?.callee ?? fn);
			throw e;
		}
		return result.value;
	};
	return fn;
};
const _parseAsync = (_Err) => {
	const fn = async (schema, value, _ctx, params) => {
		const ctx = _ctx ? {
			..._ctx,
			async: true
		} : { async: true };
		let result = schema._zod.run({
			value,
			issues: []
		}, ctx);
		if (result instanceof Promise) result = await result;
		if (result.issues.length) {
			const e = new ((params?.Err) ?? _Err)(result.issues.map((iss) => finalizeIssue(iss, ctx, config())));
			captureStackTrace(e, params?.callee ?? fn);
			throw e;
		}
		return result.value;
	};
	return fn;
};
const _safeParse = (_Err) => (schema, value, _ctx) => {
	const ctx = _ctx ? {
		..._ctx,
		async: false
	} : { async: false };
	const result = schema._zod.run({
		value,
		issues: []
	}, ctx);
	if (result instanceof Promise) throw new $ZodAsyncError();
	return result.issues.length ? failure(_Err, result.issues, ctx) : {
		success: true,
		data: result.value
	};
};
function failure(Err, issues, ctx) {
	let error;
	return {
		success: false,
		get error() {
			if (!error) {
				error = new Err(issues.map((iss) => finalizeIssue(iss, ctx, config())));
				issues = void 0;
				ctx = void 0;
			}
			return error;
		},
		set error(e) {
			error = e;
			issues = void 0;
			ctx = void 0;
		}
	};
}
const _safeParseAsync = (_Err) => async (schema, value, _ctx) => {
	const ctx = _ctx ? {
		..._ctx,
		async: true
	} : { async: true };
	let result = schema._zod.run({
		value,
		issues: []
	}, ctx);
	if (result instanceof Promise) result = await result;
	return result.issues.length ? failure(_Err, result.issues, ctx) : {
		success: true,
		data: result.value
	};
};
const COMPILE_INVALID = /* @__PURE__ */ Symbol.for("zod.compile.invalid");
const COMPILE_FALLBACK = /* @__PURE__ */ Symbol.for("zod.compile.fallback");
const validate = ((schema, value, _ctx) => {
	const validator = schema._zod.bag.validator;
	if (validator !== void 0) {
		if (validator(value) !== COMPILE_INVALID) return true;
		if (validator.definite === true && _ctx === void 0) return false;
	}
	return validateFallback(schema, value, _ctx);
});
function validateFallback(schema, value, _ctx) {
	const ctx = _ctx ? {
		..._ctx,
		async: false,
		abortEarly: true
	} : {
		async: false,
		abortEarly: true
	};
	const fallbackRun = schema._zod.bag.fallbackRun;
	let result;
	if (fallbackRun) {
		ctx[COMPILE_FALLBACK] = true;
		result = fallbackRun({
			value,
			issues: []
		}, ctx);
	} else result = schema._zod.run({
		value,
		issues: []
	}, ctx);
	if (result instanceof Promise) throw new $ZodAsyncError();
	return result.issues.length === 0;
}
const validateAsync$1 = async (schema, value, _ctx) => {
	const ctx = _ctx ? {
		..._ctx,
		async: true,
		abortEarly: true
	} : {
		async: true,
		abortEarly: true
	};
	let result = schema._zod.run({
		value,
		issues: []
	}, ctx);
	if (result instanceof Promise) result = await result;
	return result.issues.length === 0;
};
const _encode = (_Err) => {
	const parse = _parse(_Err);
	const fn = (schema, value, _ctx, _params) => {
		const ctx = _ctx ? {
			..._ctx,
			direction: "backward"
		} : { direction: "backward" };
		return parse(schema, value, ctx, finalizeParams(fn, _params));
	};
	return fn;
};
const _decode = (_Err) => {
	const parse = _parse(_Err);
	const fn = (schema, value, _ctx, _params) => {
		return parse(schema, value, _ctx, finalizeParams(fn, _params));
	};
	return fn;
};
const _encodeAsync = (_Err) => {
	const parseAsync = _parseAsync(_Err);
	const fn = async (schema, value, _ctx, _params) => {
		const ctx = _ctx ? {
			..._ctx,
			direction: "backward"
		} : { direction: "backward" };
		return await parseAsync(schema, value, ctx, finalizeParams(fn, _params));
	};
	return fn;
};
const _decodeAsync = (_Err) => {
	const parseAsync = _parseAsync(_Err);
	const fn = async (schema, value, _ctx, _params) => {
		return await parseAsync(schema, value, _ctx, finalizeParams(fn, _params));
	};
	return fn;
};
const _safeEncode = (_Err) => (schema, value, _ctx) => {
	const ctx = _ctx ? {
		..._ctx,
		direction: "backward"
	} : { direction: "backward" };
	return _safeParse(_Err)(schema, value, ctx);
};
const _safeDecode = (_Err) => (schema, value, _ctx) => {
	return _safeParse(_Err)(schema, value, _ctx);
};
const _safeEncodeAsync = (_Err) => async (schema, value, _ctx) => {
	const ctx = _ctx ? {
		..._ctx,
		direction: "backward"
	} : { direction: "backward" };
	return _safeParseAsync(_Err)(schema, value, ctx);
};
const _safeDecodeAsync = (_Err) => async (schema, value, _ctx) => {
	return _safeParseAsync(_Err)(schema, value, _ctx);
};
//#endregion
//#region ../../node_modules/.pnpm/zod@4.6.7/node_modules/zod/v4/core/regexes.js
/**
* @deprecated CUID v1 is deprecated by its authors due to information leakage
* (timestamps embedded in the id). Use {@link cuid2} instead.
* See https://github.com/paralleldrive/cuid.
*/
const cuid = /^[cC][0-9a-z]{6,}$/;
const cuid2 = /^[0-9a-z]+$/;
const ulid = /^[0-7][0-9A-HJKMNP-TV-Za-hjkmnp-tv-z]{25}$/;
const xid = /^[0-9a-vA-V]{20}$/;
const ksuid = /^[A-Za-z0-9]{27}$/;
const nanoid = /^[a-zA-Z0-9_-]{21}$/;
function nanoidOfLength(length) {
	return new RegExp(`^[a-zA-Z0-9_-]{${length}}$`);
}
/** ISO 8601-1 duration regex. Does not support the 8601-2 extensions like negative durations or fractional/negative components. */
const duration$1 = /^P(?:(\d+W)|(?!.*W)(?=\d|T\d)(\d+Y)?(\d+M)?(\d+D)?(T(?=\d)(\d+H)?(\d+M)?(\d+([.,]\d+)?S)?)?)$/;
/** A regex for any UUID-like identifier: 8-4-4-4-12 hex pattern */
const guid = /^([0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12})$/;
/** Returns a regex for validating an RFC 9562/4122 UUID.
*
* @param version Optionally specify a version 1-8. If no version is specified, all versions are supported. */
const uuid = (version) => {
	if (!version) return /^([0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[1-8][0-9a-fA-F]{3}-[89abAB][0-9a-fA-F]{3}-[0-9a-fA-F]{12}|00000000-0000-0000-0000-000000000000|ffffffff-ffff-ffff-ffff-ffffffffffff)$/;
	return new RegExp(`^([0-9a-fA-F]{8}-[0-9a-fA-F]{4}-${version}[0-9a-fA-F]{3}-[89abAB][0-9a-fA-F]{3}-[0-9a-fA-F]{12})$`);
};
/** Practical email validation */
const email = /^(?:[A-Za-z0-9_'+\-]+\.)*[A-Za-z0-9_'+\-]*[A-Za-z0-9_+-]@(?:[A-Za-z0-9][A-Za-z0-9\-]*\.)+[A-Za-z]{2,}$/;
const _emoji$1 = `^(?=[\\s\\S]*[\\p{Extended_Pictographic}\\p{Regional_Indicator}\\u20E3])[\\p{Extended_Pictographic}\\p{Emoji_Component}]+$`;
function emoji() {
	return new RegExp(_emoji$1, "u");
}
const ipv4 = /^(?:(?:25[0-5]|2[0-4][0-9]|1[0-9][0-9]|[1-9][0-9]|[0-9])\.){3}(?:25[0-5]|2[0-4][0-9]|1[0-9][0-9]|[1-9][0-9]|[0-9])$/;
const ipv6 = /^(([0-9a-fA-F]{1,4}:){7}[0-9a-fA-F]{1,4}|([0-9a-fA-F]{1,4}:){1,7}:|([0-9a-fA-F]{1,4}:){1,6}:[0-9a-fA-F]{1,4}|([0-9a-fA-F]{1,4}:){1,5}(:[0-9a-fA-F]{1,4}){1,2}|([0-9a-fA-F]{1,4}:){1,4}(:[0-9a-fA-F]{1,4}){1,3}|([0-9a-fA-F]{1,4}:){1,3}(:[0-9a-fA-F]{1,4}){1,4}|([0-9a-fA-F]{1,4}:){1,2}(:[0-9a-fA-F]{1,4}){1,5}|[0-9a-fA-F]{1,4}:((:[0-9a-fA-F]{1,4}){1,6})|:((:[0-9a-fA-F]{1,4}){1,7}|:))$/;
const cidrv4 = /^((25[0-5]|2[0-4][0-9]|1[0-9][0-9]|[1-9][0-9]|[0-9])\.){3}(25[0-5]|2[0-4][0-9]|1[0-9][0-9]|[1-9][0-9]|[0-9])\/([0-9]|[1-2][0-9]|3[0-2])$/;
const cidrv6 = /^(([0-9a-fA-F]{1,4}:){7}[0-9a-fA-F]{1,4}|([0-9a-fA-F]{1,4}:){1,7}:|([0-9a-fA-F]{1,4}:){1,6}:[0-9a-fA-F]{1,4}|([0-9a-fA-F]{1,4}:){1,5}(:[0-9a-fA-F]{1,4}){1,2}|([0-9a-fA-F]{1,4}:){1,4}(:[0-9a-fA-F]{1,4}){1,3}|([0-9a-fA-F]{1,4}:){1,3}(:[0-9a-fA-F]{1,4}){1,4}|([0-9a-fA-F]{1,4}:){1,2}(:[0-9a-fA-F]{1,4}){1,5}|[0-9a-fA-F]{1,4}:((:[0-9a-fA-F]{1,4}){1,6})|:((:[0-9a-fA-F]{1,4}){1,7}|:))\/(12[0-8]|1[01][0-9]|[1-9]?[0-9])$/;
const base64 = /^$|^(?:[0-9a-zA-Z+/]{4})*(?:(?:[0-9a-zA-Z+/]{2}==)|(?:[0-9a-zA-Z+/]{3}=))?$/;
const base64url = /^(?:[A-Za-z0-9_-]{4})*(?:[A-Za-z0-9_-]{2,3})?$/;
const httpProtocol = /^https?$/;
const e164 = /^\+[1-9]\d{6,14}$/;
const dateSource = `(?:(?:\\d\\d[2468][048]|\\d\\d[13579][26]|\\d\\d0[48]|[02468][048]00|[13579][26]00)-02-29|\\d{4}-(?:(?:0[13578]|1[02])-(?:0[1-9]|[12]\\d|3[01])|(?:0[469]|11)-(?:0[1-9]|[12]\\d|30)|(?:02)-(?:0[1-9]|1\\d|2[0-8])))`;
/** Anchors a pattern source. The interpolation lives here rather than at the call site because
* esbuild will not drop a `@__PURE__` call whose own argument interpolates a variable, but it
* will drop `anchor(dateSource)`. Keeping it inline pinned `date` into every bundle. */
function anchor(source) {
	return new RegExp(`^${source}$`);
}
const date = /*@__PURE__*/ anchor(dateSource);
function timeSource(args) {
	const hhmm = `(?:[01]\\d|2[0-3]):[0-5]\\d`;
	return typeof args.precision === "number" ? args.precision === -1 ? `${hhmm}` : args.precision === 0 ? `${hhmm}:[0-5]\\d` : `${hhmm}:[0-5]\\d\\.\\d{${args.precision}}` : args.seconds ? `${hhmm}:[0-5]\\d(?:\\.\\d+)?` : `${hhmm}(?::[0-5]\\d(?:\\.\\d+)?)?`;
}
function time(args) {
	return new RegExp(`^${timeSource(args)}$`);
}
function datetime(args) {
	const opts = ["Z"];
	if (args.offset) opts.push(`([+-](?:[01]\\d|2[0-3]):[0-5]\\d)`);
	const qualified = `${timeSource({
		precision: args.precision,
		seconds: true
	})}(?:${opts.join("|")})`;
	const timeRegex = args.local ? `${qualified}|${timeSource({ precision: args.precision })}` : qualified;
	return new RegExp(`^${dateSource}T(?:${timeRegex})$`);
}
const anyString = /^[\s\S]{0,}$/;
const number$1 = /^-?\d+(?:\.\d+)?$/;
const lowercase = /^[^A-Z]*$/;
const uppercase = /^[^a-z]*$/;
//#endregion
//#region ../../node_modules/.pnpm/zod@4.6.7/node_modules/zod/v4/core/checks.js
const $ZodCheck = /*@__PURE__*/ $constructor("$ZodCheck", (inst, def) => {
	var _a;
	inst._zod ?? (inst._zod = {});
	inst._zod.def = def;
	(_a = inst._zod).onattach ?? (_a.onattach = []);
});
/** Default `when` for length-based checks: run only on non-nullish values with a `length`. */
const _whenHasLength = (payload) => {
	const val = payload.value;
	return !nullish(val) && val.length !== void 0;
};
const numericOriginMap = {
	number: "number",
	bigint: "bigint",
	object: "date"
};
const $ZodCheckLessThan = /*@__PURE__*/ $constructor("$ZodCheckLessThan", (inst, def) => {
	$ZodCheck.init(inst, def);
	const origin = numericOriginMap[typeof def.value];
	inst._zod.check = (payload) => {
		if (def.inclusive ? payload.value <= def.value : payload.value < def.value) return;
		payload.issues.push({
			origin: numericOriginMap[typeof payload.value] ?? origin,
			code: "too_big",
			maximum: typeof def.value === "object" ? def.value.getTime() : def.value,
			input: payload.value,
			inclusive: def.inclusive,
			inst,
			continue: !def.abort
		});
	};
});
const $ZodCheckGreaterThan = /*@__PURE__*/ $constructor("$ZodCheckGreaterThan", (inst, def) => {
	$ZodCheck.init(inst, def);
	const origin = numericOriginMap[typeof def.value];
	inst._zod.check = (payload) => {
		if (def.inclusive ? payload.value >= def.value : payload.value > def.value) return;
		payload.issues.push({
			origin: numericOriginMap[typeof payload.value] ?? origin,
			code: "too_small",
			minimum: typeof def.value === "object" ? def.value.getTime() : def.value,
			input: payload.value,
			inclusive: def.inclusive,
			inst,
			continue: !def.abort
		});
	};
});
const $ZodCheckMultipleOf = /*@__PURE__*/ $constructor("$ZodCheckMultipleOf", (inst, def) => {
	$ZodCheck.init(inst, def);
	inst._zod.check = (payload) => {
		if (typeof payload.value !== typeof def.value) throw new Error("Cannot mix number and bigint in multiple_of check.");
		if (typeof payload.value === "bigint" ? def.value !== BigInt(0) && payload.value % def.value === BigInt(0) : floatSafeRemainder(payload.value, def.value) === 0) return;
		payload.issues.push({
			origin: typeof payload.value,
			code: "not_multiple_of",
			divisor: def.value,
			input: payload.value,
			inst,
			continue: !def.abort
		});
	};
});
const $ZodCheckNumberFormat = /*@__PURE__*/ $constructor("$ZodCheckNumberFormat", (inst, def) => {
	$ZodCheck.init(inst, def);
	def.format = def.format || "float64";
	const isInt = def.format?.includes("int");
	const origin = isInt ? "int" : "number";
	const [minimum, maximum] = NUMBER_FORMAT_RANGES[def.format];
	inst._zod.check = (payload) => {
		const input = payload.value;
		if (isInt) {
			if (!Number.isInteger(input)) {
				payload.issues.push({
					expected: origin,
					format: def.format,
					code: "invalid_type",
					continue: false,
					input,
					inst
				});
				return;
			}
			if (!Number.isSafeInteger(input)) {
				if (input > 0) payload.issues.push({
					input,
					code: "too_big",
					maximum: Number.MAX_SAFE_INTEGER,
					note: "Integers must be within the safe integer range.",
					inst,
					origin,
					inclusive: true,
					continue: !def.abort
				});
				else payload.issues.push({
					input,
					code: "too_small",
					minimum: Number.MIN_SAFE_INTEGER,
					note: "Integers must be within the safe integer range.",
					inst,
					origin,
					inclusive: true,
					continue: !def.abort
				});
				return;
			}
		}
		if (input < minimum) payload.issues.push({
			origin: "number",
			input,
			code: "too_small",
			minimum,
			inclusive: true,
			inst,
			continue: !def.abort
		});
		if (input > maximum) payload.issues.push({
			origin: "number",
			input,
			code: "too_big",
			maximum,
			inclusive: true,
			inst,
			continue: !def.abort
		});
	};
});
const $ZodCheckMaxLength = /*@__PURE__*/ $constructor("$ZodCheckMaxLength", (inst, def) => {
	var _a;
	$ZodCheck.init(inst, def);
	(_a = inst._zod.def).when ?? (_a.when = _whenHasLength);
	inst._zod.check = (payload) => {
		const input = payload.value;
		const units = input.length;
		if ((typeof input === "string" && units > def.maximum ? codePointLength(input) : units) <= def.maximum) return;
		const origin = getLengthableOrigin(input);
		payload.issues.push({
			origin,
			code: "too_big",
			maximum: def.maximum,
			inclusive: true,
			input,
			inst,
			continue: !def.abort
		});
	};
});
const $ZodCheckMinLength = /*@__PURE__*/ $constructor("$ZodCheckMinLength", (inst, def) => {
	var _a;
	$ZodCheck.init(inst, def);
	(_a = inst._zod.def).when ?? (_a.when = _whenHasLength);
	inst._zod.check = (payload) => {
		const input = payload.value;
		const units = input.length;
		if ((typeof input === "string" && units >= def.minimum && units < def.minimum * 2 ? codePointLength(input) : units) >= def.minimum) return;
		const origin = getLengthableOrigin(input);
		payload.issues.push({
			origin,
			code: "too_small",
			minimum: def.minimum,
			inclusive: true,
			input,
			inst,
			continue: !def.abort
		});
	};
});
const $ZodCheckLengthEquals = /*@__PURE__*/ $constructor("$ZodCheckLengthEquals", (inst, def) => {
	var _a;
	$ZodCheck.init(inst, def);
	(_a = inst._zod.def).when ?? (_a.when = _whenHasLength);
	inst._zod.check = (payload) => {
		const input = payload.value;
		const units = input.length;
		const length = typeof input === "string" && units >= def.length && units <= def.length * 2 ? codePointLength(input) : units;
		if (length === def.length) return;
		const origin = getLengthableOrigin(input);
		const tooBig = length > def.length;
		payload.issues.push({
			origin,
			...tooBig ? {
				code: "too_big",
				maximum: def.length
			} : {
				code: "too_small",
				minimum: def.length
			},
			inclusive: true,
			exact: true,
			input: payload.value,
			inst,
			continue: !def.abort
		});
	};
});
const $ZodCheckStringFormat = /*@__PURE__*/ $constructor("$ZodCheckStringFormat", (inst, def) => {
	var _a, _b;
	$ZodCheck.init(inst, def);
	if (def.pattern) (_a = inst._zod).check ?? (_a.check = (payload) => {
		def.pattern.lastIndex = 0;
		if (def.pattern.test(payload.value)) return;
		payload.issues.push({
			origin: "string",
			code: "invalid_format",
			format: def.format,
			input: payload.value,
			...def.pattern ? { pattern: def.pattern.toString() } : {},
			inst,
			continue: !def.abort
		});
	});
	else (_b = inst._zod).check ?? (_b.check = () => {});
});
const $ZodCheckRegex = /*@__PURE__*/ $constructor("$ZodCheckRegex", (inst, def) => {
	$ZodCheckStringFormat.init(inst, def);
	inst._zod.check = (payload) => {
		def.pattern.lastIndex = 0;
		if (def.pattern.test(payload.value)) return;
		payload.issues.push({
			origin: "string",
			code: "invalid_format",
			format: "regex",
			input: payload.value,
			pattern: def.pattern.toString(),
			inst,
			continue: !def.abort
		});
	};
});
const $ZodCheckLowerCase = /*@__PURE__*/ $constructor("$ZodCheckLowerCase", (inst, def) => {
	def.pattern ?? (def.pattern = lowercase);
	$ZodCheckStringFormat.init(inst, def);
});
const $ZodCheckUpperCase = /*@__PURE__*/ $constructor("$ZodCheckUpperCase", (inst, def) => {
	def.pattern ?? (def.pattern = uppercase);
	$ZodCheckStringFormat.init(inst, def);
});
const $ZodCheckIncludes = /*@__PURE__*/ $constructor("$ZodCheckIncludes", (inst, def) => {
	$ZodCheck.init(inst, def);
	const escapedRegex = escapeRegex(def.includes);
	def.pattern = new RegExp(typeof def.position === "number" ? `^.{${def.position},}${escapedRegex}` : escapedRegex);
	inst._zod.check = (payload) => {
		if (payload.value.includes(def.includes, def.position)) return;
		payload.issues.push({
			origin: "string",
			code: "invalid_format",
			format: "includes",
			includes: def.includes,
			input: payload.value,
			inst,
			continue: !def.abort
		});
	};
});
const $ZodCheckStartsWith = /*@__PURE__*/ $constructor("$ZodCheckStartsWith", (inst, def) => {
	$ZodCheck.init(inst, def);
	const pattern = new RegExp(`^${escapeRegex(def.prefix)}.*`);
	def.pattern ?? (def.pattern = pattern);
	inst._zod.check = (payload) => {
		if (payload.value.startsWith(def.prefix)) return;
		payload.issues.push({
			origin: "string",
			code: "invalid_format",
			format: "starts_with",
			prefix: def.prefix,
			input: payload.value,
			inst,
			continue: !def.abort
		});
	};
});
const $ZodCheckEndsWith = /*@__PURE__*/ $constructor("$ZodCheckEndsWith", (inst, def) => {
	$ZodCheck.init(inst, def);
	const pattern = new RegExp(`.*${escapeRegex(def.suffix)}$`);
	def.pattern ?? (def.pattern = pattern);
	inst._zod.check = (payload) => {
		if (payload.value.endsWith(def.suffix)) return;
		payload.issues.push({
			origin: "string",
			code: "invalid_format",
			format: "ends_with",
			suffix: def.suffix,
			input: payload.value,
			inst,
			continue: !def.abort
		});
	};
});
const $ZodCheckOverwrite = /*@__PURE__*/ $constructor("$ZodCheckOverwrite", (inst, def) => {
	$ZodCheck.init(inst, def);
	inst._zod.check = (payload) => {
		payload.value = def.tx(payload.value);
	};
});
//#endregion
//#region ../../node_modules/.pnpm/zod@4.6.7/node_modules/zod/v4/core/doc.js
var Doc = class {
	constructor(args = [], closed = {}) {
		this.content = [];
		this.indent = 0;
		this.args = args;
		this.closed = closed;
	}
	indented(fn) {
		this.indent += 1;
		try {
			fn(this);
		} finally {
			this.indent -= 1;
		}
	}
	write(arg) {
		if (typeof arg === "function") {
			arg(this, { execution: "sync" });
			arg(this, { execution: "async" });
			return;
		}
		const lines = arg.split("\n").filter((x) => x);
		const minIndent = Math.min(...lines.map((x) => x.length - x.trimStart().length));
		const dedented = lines.map((x) => x.slice(minIndent)).map((x) => " ".repeat(this.indent * 2) + x);
		for (const line of dedented) this.content.push(line);
	}
	compile() {
		const F = Function;
		const content = this?.content ?? [``];
		return new F(...Object.keys(this.closed), `return function (${this.args.join(", ")}) {\n${content.join("\n")}\n};`)(...Object.values(this.closed));
	}
};
//#endregion
//#region ../../node_modules/.pnpm/zod@4.6.7/node_modules/zod/v4/core/versions.js
const version = {
	major: 4,
	minor: 6,
	patch: 7
};
//#endregion
//#region ../../node_modules/.pnpm/zod@4.6.7/node_modules/zod/v4/core/schemas.js
const $ZodType = /*@__PURE__*/ $constructor("$ZodType", (inst, def) => {
	var _a;
	inst ?? (inst = {});
	inst._zod.def = def;
	inst._zod.bag = inst._zod.bag || {};
	inst._zod.version = version;
	const defChecks = inst._zod.def.checks;
	const checks = inst._zod.traits.has("$ZodCheck") ? [inst, ...defChecks ?? []] : defChecks?.length ? [...defChecks] : [];
	for (const ch of checks) for (const fn of ch._zod.onattach) fn(inst);
	if (checks.length === 0) {
		(_a = inst._zod).deferred ?? (_a.deferred = []);
		inst._zod.deferred?.push(() => {
			inst._zod.run = inst._zod.parse;
		});
	} else {
		const runChecks = (payload, checks, ctx) => {
			if (payload.memo) return payload;
			let isAborted = aborted(payload);
			let asyncResult;
			for (const ch of checks) {
				if (ch._zod.def.when) {
					if (explicitlyAborted(payload)) continue;
					if (!ch._zod.def.when(payload)) continue;
				} else if (isAborted) continue;
				const currLen = payload.issues.length;
				const _ = ch._zod.check(payload);
				if (_ instanceof Promise && ctx?.async === false) throw new $ZodAsyncError();
				if (asyncResult || _ instanceof Promise) asyncResult = (asyncResult ?? Promise.resolve()).then(async () => {
					await _;
					if (payload.issues.length === currLen) return;
					attachSchema(payload.issues, currLen, inst);
					if (!isAborted) isAborted = aborted(payload, currLen);
				});
				else {
					if (payload.issues.length === currLen) continue;
					attachSchema(payload.issues, currLen, inst);
					if (!isAborted) isAborted = aborted(payload, currLen);
				}
			}
			if (asyncResult) return asyncResult.then(() => {
				return payload;
			});
			return payload;
		};
		const handleCanaryResult = (canary, payload, ctx) => {
			if (aborted(canary)) {
				canary.aborted = true;
				return canary;
			}
			const checkResult = runChecks(payload, checks, ctx);
			if (checkResult instanceof Promise) {
				if (ctx.async === false) throw new $ZodAsyncError();
				return checkResult.then((checkResult) => inst._zod.parse(checkResult, ctx));
			}
			return inst._zod.parse(checkResult, ctx);
		};
		inst._zod.run = (payload, ctx) => {
			if (ctx.skipChecks) return inst._zod.parse(payload, ctx);
			if (ctx.direction === "backward") {
				const canary = inst._zod.parse({
					value: payload.value,
					issues: []
				}, {
					...ctx,
					skipChecks: true
				});
				if (canary instanceof Promise) return canary.then((canary) => {
					return handleCanaryResult(canary, payload, ctx);
				});
				return handleCanaryResult(canary, payload, ctx);
			}
			const result = inst._zod.parse(payload, ctx);
			if (result instanceof Promise) {
				if (ctx.async === false) throw new $ZodAsyncError();
				return result.then((result) => runChecks(result, checks, ctx));
			}
			return runChecks(result, checks, ctx);
		};
	}
}, {
	get "~standard"() {
		return hide(this, "~standard", standardProps(this));
	},
	set "~standard"(value) {
		own(this, "~standard", value);
	}
});
/** The Standard Schema surface for `inst`. Shared so wrappers can extend it without forcing it. */
const toStandardResult = (r, ctx) => r.issues.length ? { issues: r.issues.map((iss) => finalizeIssue(iss, ctx, config())) } : { value: r.value };
async function validateAsync(inst, value) {
	const ctx = { async: true };
	return toStandardResult(await inst._zod.run({
		value,
		issues: []
	}, ctx), ctx);
}
function standardProps(inst) {
	return {
		validate: (value) => {
			const ctx = { async: false };
			try {
				const r = inst._zod.run({
					value,
					issues: []
				}, ctx);
				if (!(r instanceof Promise)) return toStandardResult(r, ctx);
			} catch (_) {}
			return validateAsync(inst, value);
		},
		vendor: "zod",
		version: 1
	};
}
const $ZodString = /*@__PURE__*/ $constructor("$ZodString", (inst, def) => {
	$ZodType.init(inst, def);
	inst._zod.pattern = def.pattern ?? anyString;
	inst._zod.parse = (payload, _) => {
		if (def.coerce) try {
			payload.value = String(payload.value);
		} catch (_) {}
		if (typeof payload.value === "string") return payload;
		payload.issues.push({
			expected: "string",
			code: "invalid_type",
			input: payload.value,
			inst
		});
		return payload;
	};
});
const $ZodStringFormat = /*@__PURE__*/ $constructor("$ZodStringFormat", (inst, def) => {
	$ZodCheckStringFormat.init(inst, def);
	$ZodString.init(inst, def);
});
const $ZodGUID = /*@__PURE__*/ $constructor("$ZodGUID", (inst, def) => {
	def.pattern ?? (def.pattern = guid);
	$ZodStringFormat.init(inst, def);
});
const $ZodUUID = /*@__PURE__*/ $constructor("$ZodUUID", (inst, def) => {
	if (def.version) {
		const v = {
			v1: 1,
			v2: 2,
			v3: 3,
			v4: 4,
			v5: 5,
			v6: 6,
			v7: 7,
			v8: 8
		}[def.version];
		if (v === void 0) throw new Error(`Invalid UUID version: "${def.version}"`);
		def.pattern ?? (def.pattern = uuid(v));
	} else def.pattern ?? (def.pattern = uuid());
	$ZodStringFormat.init(inst, def);
});
const $ZodEmail = /*@__PURE__*/ $constructor("$ZodEmail", (inst, def) => {
	def.pattern ?? (def.pattern = email);
	$ZodStringFormat.init(inst, def);
});
function canParseURL(input) {
	try {
		if (typeof URL !== "undefined" && typeof URL.canParse === "function") return URL.canParse(input);
		new URL(input);
		return true;
	} catch {
		return false;
	}
}
function validateURL(trimmed, def) {
	if (!("normalize" in def) && !("hostname" in def) && !("protocol" in def)) return canParseURL(trimmed) || 2;
	return parseURLObject(trimmed, def);
}
/** Parses a URL while preserving the non-normalizing HTTP guard. */
function parseURLObject(trimmed, def) {
	if (!def.normalize && def.protocol?.source === httpProtocol.source && !/^https?:\/\//i.test(trimmed)) return 1;
	try {
		if (typeof URL !== "undefined") {
			const URLStatic = URL;
			if (typeof URLStatic.parse === "function") return URLStatic.parse(trimmed) ?? 2;
		}
		return new URL(trimmed);
	} catch {
		return 2;
	}
}
const asciiTabOrNewline = /[\t\n\r]/g;
/** The URL parser deletes every ASCII tab, LF and CR from its input before it parses, so `new URL("https://exa\nmple.com")` reports on `example.com`. Applying the same deletion to the returned value closes the half of that divergence which can move the host; the parser's other rewrite, stripping C0 controls at the edges, cannot. */
function stripTabAndNewline(value) {
	return value.replace(asciiTabOrNewline, "");
}
function urlHostnameOk(url, hostname) {
	hostname.lastIndex = 0;
	return hostname.test(url.hostname);
}
function urlProtocolOk(url, protocol) {
	protocol.lastIndex = 0;
	return protocol.test(url.protocol.endsWith(":") ? url.protocol.slice(0, -1) : url.protocol);
}
const $ZodURL = /*@__PURE__*/ $constructor("$ZodURL", (inst, def) => {
	$ZodStringFormat.init(inst, def);
	inst._zod.check = (payload) => {
		try {
			const trimmed = payload.value.trim();
			const url = validateURL(trimmed, def);
			if (url === 1) {
				payload.issues.push({
					code: "invalid_format",
					format: "url",
					note: "Invalid URL format",
					input: payload.value,
					inst,
					continue: !def.abort
				});
				return;
			}
			if (url === 2) {
				payload.issues.push({
					code: "invalid_format",
					format: "url",
					input: payload.value,
					inst,
					continue: !def.abort
				});
				return;
			}
			if (url === true) {
				payload.value = stripTabAndNewline(trimmed);
				return;
			}
			if (def.hostname && !urlHostnameOk(url, def.hostname)) payload.issues.push({
				code: "invalid_format",
				format: "url",
				note: "Invalid hostname",
				pattern: def.hostname.source,
				input: payload.value,
				inst,
				continue: !def.abort
			});
			if (def.protocol && !urlProtocolOk(url, def.protocol)) payload.issues.push({
				code: "invalid_format",
				format: "url",
				note: "Invalid protocol",
				pattern: def.protocol.source,
				input: payload.value,
				inst,
				continue: !def.abort
			});
			payload.value = def.normalize ? url.href : stripTabAndNewline(trimmed);
			return;
		} catch (_) {
			payload.issues.push({
				code: "invalid_format",
				format: "url",
				input: payload.value,
				inst,
				continue: !def.abort
			});
		}
	};
});
const $ZodEmoji = /*@__PURE__*/ $constructor("$ZodEmoji", (inst, def) => {
	def.pattern ?? (def.pattern = emoji());
	$ZodStringFormat.init(inst, def);
});
const $ZodNanoID = /*@__PURE__*/ $constructor("$ZodNanoID", (inst, def) => {
	if (def.length !== void 0 && (!Number.isInteger(def.length) || def.length < 1)) throw new Error(`Invalid nanoid length: ${def.length}`);
	def.pattern ?? (def.pattern = def.length === void 0 ? nanoid : nanoidOfLength(def.length));
	$ZodStringFormat.init(inst, def);
});
/**
* @deprecated CUID v1 is deprecated by its authors due to information leakage
* (timestamps embedded in the id). Use {@link $ZodCUID2} instead.
* See https://github.com/paralleldrive/cuid.
*/
const $ZodCUID = /*@__PURE__*/ $constructor("$ZodCUID", (inst, def) => {
	def.pattern ?? (def.pattern = cuid);
	$ZodStringFormat.init(inst, def);
});
const $ZodCUID2 = /*@__PURE__*/ $constructor("$ZodCUID2", (inst, def) => {
	def.pattern ?? (def.pattern = cuid2);
	$ZodStringFormat.init(inst, def);
});
const $ZodULID = /*@__PURE__*/ $constructor("$ZodULID", (inst, def) => {
	def.pattern ?? (def.pattern = ulid);
	$ZodStringFormat.init(inst, def);
});
const $ZodXID = /*@__PURE__*/ $constructor("$ZodXID", (inst, def) => {
	def.pattern ?? (def.pattern = xid);
	$ZodStringFormat.init(inst, def);
});
const $ZodKSUID = /*@__PURE__*/ $constructor("$ZodKSUID", (inst, def) => {
	def.pattern ?? (def.pattern = ksuid);
	$ZodStringFormat.init(inst, def);
});
const $ZodISODateTime = /*@__PURE__*/ $constructor("$ZodISODateTime", (inst, def) => {
	def.pattern ?? (def.pattern = datetime(def));
	$ZodStringFormat.init(inst, def);
});
const $ZodISODate = /*@__PURE__*/ $constructor("$ZodISODate", (inst, def) => {
	def.pattern ?? (def.pattern = date);
	$ZodStringFormat.init(inst, def);
});
const $ZodISOTime = /*@__PURE__*/ $constructor("$ZodISOTime", (inst, def) => {
	def.pattern ?? (def.pattern = time(def));
	$ZodStringFormat.init(inst, def);
});
const $ZodISODuration = /*@__PURE__*/ $constructor("$ZodISODuration", (inst, def) => {
	def.pattern ?? (def.pattern = duration$1);
	$ZodStringFormat.init(inst, def);
});
const $ZodIPv4 = /*@__PURE__*/ $constructor("$ZodIPv4", (inst, def) => {
	def.pattern ?? (def.pattern = ipv4);
	$ZodStringFormat.init(inst, def);
});
/** An IPv6 address is written with hex digits, colons and dots, and nothing else. The guard is what makes the check below an IPv6 check: `new URL("http://[...]")` parses an authority, not an address, so `@` and `\` re-delimit it and `"::@1\\"` validates against the host `0.0.0.1`. The URL parser also deletes ASCII tab, LF and CR rather than failing, which is how `"::1\n"` validated as `::1`. */
const ipv6Alphabet = /^[0-9a-fA-F:.]+$/;
function isValidIPv6(value) {
	if (!ipv6Alphabet.test(value)) return false;
	return canParseURL(`http://[${value}]`);
}
const $ZodIPv6 = /*@__PURE__*/ $constructor("$ZodIPv6", (inst, def) => {
	def.pattern ?? (def.pattern = ipv6);
	$ZodStringFormat.init(inst, def);
	inst._zod.check = (payload) => {
		if (!isValidIPv6(payload.value)) payload.issues.push({
			code: "invalid_format",
			format: "ipv6",
			input: payload.value,
			inst,
			continue: !def.abort
		});
	};
});
const $ZodCIDRv4 = /*@__PURE__*/ $constructor("$ZodCIDRv4", (inst, def) => {
	def.pattern ?? (def.pattern = cidrv4);
	$ZodStringFormat.init(inst, def);
});
function isValidCIDRv6(value) {
	const parts = value.split("/");
	if (parts.length !== 2) return false;
	const [address, prefix] = parts;
	if (!prefix) return false;
	const prefixNum = Number(prefix);
	if (`${prefixNum}` !== prefix) return false;
	if (prefixNum < 0 || prefixNum > 128) return false;
	return isValidIPv6(address);
}
const $ZodCIDRv6 = /*@__PURE__*/ $constructor("$ZodCIDRv6", (inst, def) => {
	def.pattern ?? (def.pattern = cidrv6);
	$ZodStringFormat.init(inst, def);
	inst._zod.check = (payload) => {
		if (!isValidCIDRv6(payload.value)) payload.issues.push({
			code: "invalid_format",
			format: "cidrv6",
			input: payload.value,
			inst,
			continue: !def.abort
		});
	};
});
function isValidBase64(data) {
	if (data === "") return true;
	if (/\s/.test(data)) return false;
	if (data.length % 4 !== 0) return false;
	try {
		atob(data);
		return true;
	} catch {
		return false;
	}
}
const base64Charset = /^[0-9a-zA-Z+/]*={0,2}$/;
const $ZodBase64 = /*@__PURE__*/ $constructor("$ZodBase64", (inst, def) => {
	def.pattern ?? (def.pattern = base64Charset);
	$ZodStringFormat.init(inst, def);
	inst._zod.check = (payload) => {
		if (isValidBase64(payload.value)) return;
		payload.issues.push({
			code: "invalid_format",
			format: "base64",
			input: payload.value,
			inst,
			continue: !def.abort
		});
	};
});
const base64urlCharset = /^[A-Za-z0-9_-]*$/;
function isValidBase64URL(data) {
	if (!base64urlCharset.test(data)) return false;
	const base64 = data.replace(/[-_]/g, (c) => c === "-" ? "+" : "/");
	return isValidBase64(base64.padEnd(Math.ceil(base64.length / 4) * 4, "="));
}
const $ZodBase64URL = /*@__PURE__*/ $constructor("$ZodBase64URL", (inst, def) => {
	def.pattern ?? (def.pattern = base64urlCharset);
	$ZodStringFormat.init(inst, def);
	inst._zod.check = (payload) => {
		if (isValidBase64URL(payload.value)) return;
		payload.issues.push({
			code: "invalid_format",
			format: "base64url",
			input: payload.value,
			inst,
			continue: !def.abort
		});
	};
});
const $ZodE164 = /*@__PURE__*/ $constructor("$ZodE164", (inst, def) => {
	def.pattern ?? (def.pattern = e164);
	$ZodStringFormat.init(inst, def);
});
function isValidJWT(token, algorithm = null) {
	try {
		const tokensParts = token.split(".");
		if (tokensParts.length !== 3) return false;
		const [header] = tokensParts;
		if (!header) return false;
		const parsedHeader = JSON.parse(atob(header));
		if ("typ" in parsedHeader && parsedHeader?.typ !== "JWT") return false;
		if (!parsedHeader.alg) return false;
		if (algorithm && (!("alg" in parsedHeader) || parsedHeader.alg !== algorithm)) return false;
		return true;
	} catch {
		return false;
	}
}
const $ZodJWT = /*@__PURE__*/ $constructor("$ZodJWT", (inst, def) => {
	$ZodStringFormat.init(inst, def);
	inst._zod.check = (payload) => {
		if (isValidJWT(payload.value, def.alg)) return;
		payload.issues.push({
			code: "invalid_format",
			format: "jwt",
			input: payload.value,
			inst,
			continue: !def.abort
		});
	};
});
const $ZodNumber = /*@__PURE__*/ $constructor("$ZodNumber", (inst, def) => {
	$ZodType.init(inst, def);
	inst._zod.pattern = number$1;
	inst._zod.parse = (payload, _ctx) => {
		if (def.coerce) try {
			payload.value = Number(payload.value);
		} catch (_) {}
		const input = payload.value;
		if (typeof input === "number" && !Number.isNaN(input) && Number.isFinite(input)) return payload;
		const received = typeof input === "number" ? Number.isNaN(input) ? "NaN" : !Number.isFinite(input) ? String(input) : void 0 : void 0;
		payload.issues.push({
			expected: "number",
			code: "invalid_type",
			input,
			inst,
			...received ? { received } : {}
		});
		return payload;
	};
});
const $ZodNumberFormat = /*@__PURE__*/ $constructor("$ZodNumberFormat", (inst, def) => {
	$ZodCheckNumberFormat.init(inst, def);
	$ZodNumber.init(inst, def);
});
const $ZodUnknown = /*@__PURE__*/ $constructor("$ZodUnknown", (inst, def) => {
	$ZodType.init(inst, def);
	inst._zod.parse = (payload) => payload;
});
const $ZodNever = /*@__PURE__*/ $constructor("$ZodNever", (inst, def) => {
	$ZodType.init(inst, def);
	inst._zod.parse = (payload, _ctx) => {
		payload.issues.push({
			expected: "never",
			code: "invalid_type",
			input: payload.value,
			inst
		});
		return payload;
	};
});
function capSize(inst, size) {
	const caps = sizeCaps(inst._zod.def.checks);
	if (!caps.length) return;
	const cap = Math.min(...caps.map((c) => c[0]));
	const parse = inst._zod.parse;
	inst._zod.parse = (payload, ctx) => {
		const n = size(payload.value);
		if (n > cap && !ctx?.skipChecks && ctx?.direction !== "backward") {
			for (const [max, ch] of sizeCaps(inst._zod.def.checks)) if (n > max && ch._zod.def.when(payload)) {
				const start = payload.issues.length;
				ch._zod.check(payload);
				payload.issues[start].continue = false;
				attachSchema(payload.issues, start, inst);
				return payload;
			}
		}
		return parse(payload, ctx);
	};
}
const arraySize = (input) => Array.isArray(input) ? input.length : -1;
function handleArrayResult(result, final, index) {
	if (result.issues.length) final.issues.push(...prefixIssues(index, result.issues));
	final.value[index] = result.value;
}
const $ZodArray = /*@__PURE__*/ $constructor("$ZodArray", (inst, def) => {
	$ZodType.init(inst, def);
	const memo = globalConfig.memoizer;
	memo?.attach(inst);
	inst._zod.parse = (payload, ctx) => {
		const input = payload.value;
		if (!Array.isArray(input)) {
			payload.issues.push({
				expected: "array",
				code: "invalid_type",
				input,
				inst
			});
			return payload;
		}
		payload.value = memo ? memo.alloc(inst, payload, Array(input.length), ctx) : Array(input.length);
		const proms = [];
		const abortEarly = ctx?.abortEarly;
		for (let i = 0; i < input.length; i++) {
			const item = input[i];
			const result = def.element._zod.run({
				value: item,
				issues: []
			}, ctx);
			if (result instanceof Promise) proms.push(result.then((result) => handleArrayResult(result, payload, i)));
			else {
				handleArrayResult(result, payload, i);
				if (abortEarly && result.issues.length !== 0 && aborted(result)) break;
			}
		}
		if (proms.length) return Promise.all(proms).then(() => payload);
		return payload;
	};
	capSize(inst, arraySize);
});
function handlePropertyResult(result, final, key, input, optin, optout) {
	const isPresent = key in input;
	const isOptionalOut = optout === "optional";
	if (!isPresent && isOptionalOut && optin === "optional") return;
	if (result.issues.length) {
		if (optin !== void 0 && isOptionalOut && !isPresent) return;
		final.issues.push(...prefixIssues(key, result.issues));
	}
	if (!isPresent && optin === void 0) {
		if (!result.issues.length) final.issues.push({
			code: "invalid_type",
			expected: "nonoptional",
			input: void 0,
			path: [key]
		});
		return;
	}
	if (result.value === void 0) {
		if (isPresent || optin === "defaulted" && !isOptionalOut) final.value[key] = void 0;
	} else final.value[key] = result.value;
}
const NO_SYMBOL_KEYS = [];
function normalizeDef(def) {
	const keys = Object.keys(def.shape);
	const ownSymbols = Object.getOwnPropertySymbols(def.shape);
	const symbolKeys = ownSymbols.length ? ownSymbols : NO_SYMBOL_KEYS;
	const allKeys = symbolKeys.length ? [...keys, ...symbolKeys] : keys;
	for (const k of allKeys) if (!def.shape?.[k]?._zod?.traits?.has("$ZodType")) throw new Error(`Invalid element at key "${String(k)}": expected a Zod schema`);
	const okeys = optionalKeys(def.shape);
	return {
		...def,
		allKeys,
		symbolKeys,
		keySet: new Set(keys),
		numKeys: keys.length,
		optionalKeys: new Set(okeys)
	};
}
function handleCatchall(proms, input, payload, ctx, def, inst, abortEarly) {
	const unrecognized = [];
	const keySet = def.keySet;
	const _catchall = def.catchall._zod;
	const t = _catchall.def.type;
	const optin = _catchall.optin;
	const optout = _catchall.optout;
	let seen = 0;
	for (const key in input) {
		if (abortEarly && payload.issues.length !== seen) {
			if (aborted(payload, seen)) break;
			seen = payload.issues.length;
		}
		if (keySet.has(key)) continue;
		if (key === "__proto__") {
			if (t === "never") unrecognized.push(key);
			continue;
		}
		if (t === "never") {
			unrecognized.push(key);
			continue;
		}
		const r = _catchall.run({
			value: input[key],
			issues: []
		}, ctx);
		if (r instanceof Promise) proms.push(r.then((r) => handlePropertyResult(r, payload, key, input, optin, optout)));
		else handlePropertyResult(r, payload, key, input, optin, optout);
	}
	if (unrecognized.length) payload.issues.push({
		code: "unrecognized_keys",
		keys: unrecognized,
		input,
		inst,
		continue: true
	});
	if (!proms.length) return payload;
	return Promise.all(proms).then(() => {
		return payload;
	});
}
const $ZodObject = /*@__PURE__*/ $constructor("$ZodObject", (inst, def) => {
	$ZodType.init(inst, def);
	const desc = Object.getOwnPropertyDescriptor(def, "shape");
	const sh = desc?.get ? desc.get.raw : def.shape ?? {};
	if (sh) {
		const get = () => {
			const newSh = { ...sh };
			Object.defineProperty(def, "shape", { value: newSh });
			get.raw = newSh;
			return newSh;
		};
		get.raw = sh;
		Object.defineProperty(def, "shape", { get });
	}
	const _normalized = cached(() => normalizeDef(def));
	defineLazyInternal(inst, "propValues", (zod) => {
		const shape = zod.def.shape;
		const propValues = {};
		for (const key in shape) {
			const field = shape[key]._zod;
			if (field.values) {
				if (!Object.prototype.hasOwnProperty.call(propValues, key)) assignProp(propValues, key, /* @__PURE__ */ new Set());
				for (const v of field.values) propValues[key].add(v);
				if (field.optin !== void 0) propValues[key].add(void 0);
			}
		}
		return propValues;
	});
	const isObject$1 = isObject;
	const catchall = def.catchall;
	let value;
	const memo = globalConfig.memoizer;
	memo?.attach(inst);
	inst._zod.parse = (payload, ctx) => {
		value ?? (value = _normalized.value);
		const input = payload.value;
		if (!isObject$1(input)) {
			payload.issues.push({
				expected: "object",
				code: "invalid_type",
				input,
				inst
			});
			return payload;
		}
		payload.value = memo ? memo.alloc(inst, payload, {}, ctx) : {};
		const proms = [];
		const shape = value.shape;
		const abortEarly = ctx?.abortEarly;
		let seen = payload.issues.length;
		for (const key of value.allKeys) {
			if (abortEarly && payload.issues.length !== seen) {
				if (aborted(payload, seen)) break;
				seen = payload.issues.length;
			}
			if (key === "__proto__") continue;
			const el = shape[key];
			const optin = el._zod.optin;
			const optout = el._zod.optout;
			const r = el._zod.run({
				value: input[key],
				issues: []
			}, ctx);
			if (r instanceof Promise) proms.push(r.then((r) => handlePropertyResult(r, payload, key, input, optin, optout)));
			else handlePropertyResult(r, payload, key, input, optin, optout);
		}
		if (!catchall) return proms.length ? Promise.all(proms).then(() => payload) : payload;
		return handleCatchall(proms, input, payload, ctx, _normalized.value, inst, abortEarly === true);
	};
});
const $ZodObjectJIT = /*@__PURE__*/ $constructor("$ZodObjectJIT", (inst, def) => {
	$ZodObject.init(inst, def);
	const superParse = inst._zod.parse;
	const _normalized = cached(() => normalizeDef(def));
	const memo = globalConfig.memoizer;
	const generateFastpass = (shape) => {
		const normalized = _normalized.value;
		const syms = normalized.symbolKeys;
		const doc = new Doc(["payload", "ctx"], {
			shape,
			inst,
			memo,
			syms
		});
		const parseStr = (k) => `shape[${k}]._zod.run({ value: input[${k}], issues: [] }, ctx)`;
		const prefixStr = (id, k) => `
          let ${id}_ab = false;
          for (let i = 0; i < ${id}.issues.length; i++) {
            const iss = ${id}.issues[i];
            iss.path = iss.path ? [${k}, ...iss.path] : [${k}];
            payload.issues.push(iss);
            if (iss.continue !== true) ${id}_ab = true;
          }
          if (${id}_ab && ctx && ctx.abortEarly) {
            payload.value = newResult;
            return payload;
          }`;
		doc.write(`const input = payload.value;`);
		const ids = Object.create(null);
		let counter = 0;
		for (const key of normalized.allKeys) ids[key] = `key_${counter++}`;
		doc.write(memo ? `const newResult = memo.alloc(inst, payload, {}, ctx);` : `const newResult = {};`);
		for (const key of normalized.allKeys) {
			if (key === "__proto__") continue;
			const id = ids[key];
			const k = typeof key === "symbol" ? `syms[${syms.indexOf(key)}]` : esc(key);
			const isPresent = `${k} in input`;
			const schema = shape[key];
			const optin = schema?._zod?.optin;
			const isOptionalIn = optin !== void 0;
			const isOptionalOut = schema?._zod?.optout === "optional";
			doc.write(`const ${id} = ${parseStr(k)};`);
			if (isOptionalIn && isOptionalOut) {
				const assign = optin === "optional" ? `${id}_present` : `${id}.value !== undefined || ${id}_present`;
				doc.write(`
        const ${id}_present = ${isPresent};
        if (!${id}.issues.length || ${id}_present) {
          if (${id}.issues.length) {${prefixStr(id, k)}
          }

          if (${assign}) {
            newResult[${k}] = ${id}.value;
          }
        }

      `);
			} else if (!isOptionalIn) doc.write(`
        const ${id}_present = ${isPresent};
        if (${id}.issues.length) {${prefixStr(id, k)}
        }
        if (!${id}_present && !${id}.issues.length) {
          payload.issues.push({
            code: "invalid_type",
            expected: "nonoptional",
            input: undefined,
            path: [${k}]
          });
          if (ctx && ctx.abortEarly) {
            payload.value = newResult;
            return payload;
          }
        }

        if (${id}_present) {
          newResult[${k}] = ${id}.value;
        }

      `);
			else {
				doc.write(`
        if (${id}.issues.length) {${prefixStr(id, k)}
        }
      `);
				if (optin === "defaulted") doc.write(`newResult[${k}] = ${id}.value;`);
				else doc.write(`
        if (${id}.value !== undefined || ${isPresent}) {
          newResult[${k}] = ${id}.value;
        }
      `);
			}
		}
		doc.write(`payload.value = newResult;`);
		doc.write(`return payload;`);
		return doc.compile();
	};
	let fastpass;
	const isObject$2 = isObject;
	const jit = !globalConfig.jitless;
	const fastEnabled = jit && allowsEval.value;
	const catchall = def.catchall;
	let value;
	inst._zod.parse = (payload, ctx) => {
		value ?? (value = _normalized.value);
		const input = payload.value;
		if (!isObject$2(input)) {
			payload.issues.push({
				expected: "object",
				code: "invalid_type",
				input,
				inst
			});
			return payload;
		}
		if (jit && fastEnabled && ctx?.async === false && ctx.jitless !== true) {
			if (!fastpass) fastpass = generateFastpass(def.shape);
			payload = fastpass(payload, ctx);
			if (!catchall) return payload;
			return handleCatchall([], input, payload, ctx, value, inst, ctx?.abortEarly === true);
		}
		return superParse(payload, ctx);
	};
});
function handleUnionResults(results, final, inst, ctx) {
	for (const result of results) if (result.issues.length === 0) {
		final.value = result.value;
		return final;
	}
	const nonaborted = results.filter((r) => !aborted(r));
	if (nonaborted.length === 1) {
		final.value = nonaborted[0].value;
		return nonaborted[0];
	}
	final.issues.push({
		code: "invalid_union",
		input: final.value,
		inst,
		errors: results.map((result) => result.issues.map((iss) => finalizeIssue(iss, ctx, config())))
	});
	return final;
}
const $ZodUnion = /*@__PURE__*/ $constructor("$ZodUnion", (inst, def) => {
	$ZodType.init(inst, def);
	defineLazyInternal(inst, "optin", (zod) => zod.def.options.some((o) => o._zod.optin === "defaulted") ? "defaulted" : zod.def.options.some((o) => o._zod.optin !== void 0) ? "optional" : void 0);
	defineLazyInternal(inst, "optout", (zod) => zod.def.options.some((o) => o._zod.optout === "optional") ? "optional" : void 0);
	defineLazyInternal(inst, "values", (zod) => {
		if (zod.def.options.every((o) => o._zod.values)) return new Set(zod.def.options.flatMap((option) => Array.from(option._zod.values)));
	});
	defineLazyInternal(inst, "pattern", (zod) => {
		if (zod.def.options.every((o) => o._zod.pattern)) {
			const patterns = zod.def.options.map((o) => o._zod.pattern);
			return new RegExp(`^(${patterns.map((p) => cleanRegex(p.source)).join("|")})$`);
		}
	});
	const first = def.options.length === 1 ? def.options[0]._zod.run : null;
	inst._zod.parse = (payload, ctx) => {
		if (first) return first(payload, ctx);
		let async = false;
		const results = [];
		for (const option of def.options) {
			const result = option._zod.run({
				value: payload.value,
				issues: []
			}, ctx);
			if (result instanceof Promise) {
				results.push(result);
				async = true;
			} else {
				if (result.issues.length === 0) return result;
				results.push(result);
			}
		}
		if (!async) return handleUnionResults(results, payload, inst, ctx);
		return Promise.all(results).then((results) => {
			return handleUnionResults(results, payload, inst, ctx);
		});
	};
});
function discriminatorMap(def) {
	const map = /* @__PURE__ */ new Map();
	for (const option of def.options) {
		const values = option._zod.propValues?.[def.discriminator];
		if (!values || values.size === 0) throw new Error(`Invalid discriminated union option at index "${def.options.indexOf(option)}"`);
		for (const value of values) if (map.has(value)) {
			if (value !== void 0) throw new Error(`Duplicate discriminator value "${String(value)}"`);
			map.set(value, null);
		} else map.set(value, option);
	}
	return map;
}
const $ZodDiscriminatedUnion = /*@__PURE__*/ $constructor("$ZodDiscriminatedUnion", (inst, def) => {
	def.inclusive = false;
	$ZodUnion.init(inst, def);
	const _super = inst._zod.parse;
	defineLazyInternal(inst, "propValues", (zod) => {
		const propValues = {};
		let undefinedCount = 0;
		for (const option of zod.def.options) {
			const pv = option._zod.propValues;
			if (!pv || Object.keys(pv).length === 0) throw new Error(`Invalid discriminated union option at index "${zod.def.options.indexOf(option)}"`);
			if (pv[zod.def.discriminator]?.has(void 0)) undefinedCount++;
			for (const [k, v] of Object.entries(pv)) {
				if (!Object.prototype.hasOwnProperty.call(propValues, k)) assignProp(propValues, k, /* @__PURE__ */ new Set());
				for (const val of v) propValues[k].add(val);
			}
		}
		if (!zod.def.unionFallback && undefinedCount > 1) propValues[zod.def.discriminator]?.delete(void 0);
		return propValues;
	});
	def.options.forEach((option, i) => {
		const propShape = rawShape(option._zod.def);
		if (propShape && !Object.prototype.hasOwnProperty.call(propShape, def.discriminator)) throw new Error(`Invalid discriminated union option at index "${i}"`);
	});
	const disc = cached(() => discriminatorMap(def));
	inst._zod.parse = (payload, ctx) => {
		const input = payload.value;
		if (!isObject(input)) {
			payload.issues.push({
				code: "invalid_type",
				expected: "object",
				input,
				inst
			});
			return payload;
		}
		const value = input?.[def.discriminator];
		const opt = disc.value.get(value);
		if (opt && (value !== void 0 || ctx.direction !== "backward")) return opt._zod.run(payload, ctx);
		if (def.unionFallback || ctx.direction === "backward") return _super(payload, ctx);
		payload.issues.push({
			code: "invalid_union",
			errors: [],
			note: "No matching discriminator",
			discriminator: def.discriminator,
			options: Array.from(disc.value.keys()).filter((value) => disc.value.get(value) !== null),
			input,
			path: [def.discriminator],
			inst
		});
		return payload;
	};
});
const $ZodIntersection = /*@__PURE__*/ $constructor("$ZodIntersection", (inst, def) => {
	$ZodType.init(inst, def);
	inst._zod.parse = (payload, ctx) => {
		const input = payload.value;
		const left = def.left._zod.run({
			value: input,
			issues: []
		}, ctx);
		const right = def.right._zod.run({
			value: input,
			issues: []
		}, ctx);
		if (left instanceof Promise || right instanceof Promise) return Promise.all([left, right]).then(([left, right]) => {
			return handleIntersectionResults(payload, left, right);
		});
		return handleIntersectionResults(payload, left, right);
	};
});
function mergeValues(a, b) {
	if (a === b) return {
		valid: true,
		data: a
	};
	if (a instanceof Date && b instanceof Date && +a === +b) return {
		valid: true,
		data: a
	};
	if (isPlainObject(a) && isPlainObject(b)) {
		const bKeys = Object.keys(b);
		const sharedKeys = Object.keys(a).filter((key) => bKeys.indexOf(key) !== -1);
		const newObj = {
			...a,
			...b
		};
		if (Object.prototype.hasOwnProperty.call(newObj, "__proto__")) delete newObj.__proto__;
		for (const key of sharedKeys) {
			if (key === "__proto__") continue;
			const sharedValue = mergeValues(a[key], b[key]);
			if (!sharedValue.valid) return {
				valid: false,
				mergeErrorPath: [key, ...sharedValue.mergeErrorPath]
			};
			newObj[key] = sharedValue.data;
		}
		return {
			valid: true,
			data: newObj
		};
	}
	if (Array.isArray(a) && Array.isArray(b)) {
		if (a.length !== b.length) return {
			valid: false,
			mergeErrorPath: []
		};
		const newArray = [];
		for (let index = 0; index < a.length; index++) {
			const itemA = a[index];
			const itemB = b[index];
			const sharedValue = mergeValues(itemA, itemB);
			if (!sharedValue.valid) return {
				valid: false,
				mergeErrorPath: [index, ...sharedValue.mergeErrorPath]
			};
			newArray.push(sharedValue.data);
		}
		return {
			valid: true,
			data: newArray
		};
	}
	return {
		valid: false,
		mergeErrorPath: []
	};
}
function handleIntersectionResults(result, left, right) {
	const unrecKeys = /* @__PURE__ */ new Map();
	let unrecIssue;
	const keyIssues = /* @__PURE__ */ new Map();
	const collect = (iss, side) => {
		let keys;
		if (iss.code === "unrecognized_keys" && !iss.path?.length) {
			unrecIssue ?? (unrecIssue = iss);
			keys = iss.keys;
		} else if (iss.code === "invalid_key" && iss.origin === "record" && iss.path?.length === 1) {
			const k = String(iss.path[0]);
			if (!keyIssues.has(k)) keyIssues.set(k, iss);
			keys = [k];
		} else return false;
		for (const k of keys) {
			if (!unrecKeys.has(k)) unrecKeys.set(k, {});
			unrecKeys.get(k)[side] = true;
		}
		return true;
	};
	for (const iss of left.issues) if (!collect(iss, "l")) result.issues.push(iss);
	for (const iss of right.issues) if (!collect(iss, "r")) result.issues.push(iss);
	const bothKeys = [...unrecKeys].filter(([, f]) => f.l && f.r).map(([k]) => k);
	if (bothKeys.length) {
		const aggregated = unrecIssue ? bothKeys.filter((k) => unrecIssue.keys.includes(k)) : [];
		if (aggregated.length) result.issues.push({
			...unrecIssue,
			keys: aggregated
		});
		for (const k of bothKeys) if (!aggregated.includes(k) && keyIssues.has(k)) result.issues.push(keyIssues.get(k));
	}
	const merged = mergeValues(left.value, right.value);
	if (!merged.valid) {
		if (aborted(result)) return result;
		throw new Error(`Unmergable intersection. Error path: ${JSON.stringify(merged.mergeErrorPath)}`);
	}
	result.value = merged.data;
	return result;
}
const $ZodEnum = /*@__PURE__*/ $constructor("$ZodEnum", (inst, def) => {
	$ZodType.init(inst, def);
	const values = getEnumValues(def.entries);
	const valuesSet = new Set(values);
	inst._zod.values = valuesSet;
	defineLazyInternal(inst, "pattern", (zod) => {
		const patternValues = getEnumValues(zod.def.entries).filter((k) => propertyKeyTypes.has(typeof k));
		return new RegExp(patternValues.length ? `^(${patternValues.map((o) => escapeRegex(o.toString())).join("|")})$` : "^[^\\s\\S]$");
	});
	inst._zod.parse = (payload, _ctx) => {
		const input = payload.value;
		if (valuesSet.has(input)) return payload;
		payload.issues.push({
			code: "invalid_value",
			values,
			input,
			inst
		});
		return payload;
	};
});
const $ZodLiteral = /*@__PURE__*/ $constructor("$ZodLiteral", (inst, def) => {
	$ZodType.init(inst, def);
	const values = new Set(def.values);
	inst._zod.values = values;
	defineLazyInternal(inst, "pattern", (zod) => {
		const vals = zod.def.values;
		return new RegExp(vals.length ? `^(${vals.map((o) => typeof o === "string" ? escapeRegex(o) : o ? escapeRegex(o.toString()) : String(o)).join("|")})$` : "^[^\\s\\S]$");
	});
	inst._zod.parse = (payload, _ctx) => {
		const input = payload.value;
		if (values.has(input)) return payload;
		payload.issues.push({
			code: "invalid_value",
			values: def.values,
			input,
			inst
		});
		return payload;
	};
});
const $ZodTransform = /*@__PURE__*/ $constructor("$ZodTransform", (inst, def) => {
	$ZodType.init(inst, def);
	inst._zod.optin = "optional";
	globalConfig.memoizer?.guard(inst);
	inst._zod.parse = (payload, ctx) => {
		if (ctx.direction === "backward") throw new $ZodEncodeError(inst.constructor.name);
		const _out = def.transform(payload.value, payload);
		if (ctx.async) return (_out instanceof Promise ? _out : Promise.resolve(_out)).then((output) => {
			payload.value = output;
			return payload;
		});
		if (_out instanceof Promise) throw new $ZodAsyncError();
		payload.value = _out;
		return payload;
	};
});
function handleOptionalResult(payload, result) {
	payload.value = result.issues.length ? void 0 : result.value;
	return payload;
}
const $ZodOptional = /*@__PURE__*/ $constructor("$ZodOptional", (inst, def) => {
	$ZodType.init(inst, def);
	defineLazyInternal(inst, "optin", (zod) => zod.def.innerType._zod.optin === "defaulted" ? "defaulted" : "optional");
	inst._zod.optout = "optional";
	defineLazyInternal(inst, "values", (zod) => {
		const values = zod.def.innerType._zod.values;
		return values ? /* @__PURE__ */ new Set([...values, void 0]) : void 0;
	});
	defineLazyInternal(inst, "pattern", (zod) => {
		const pattern = zod.def.innerType._zod.pattern;
		return pattern ? new RegExp(`^(${cleanRegex(pattern.source)})?$`) : void 0;
	});
	inst._zod.parse = (payload, ctx) => {
		if (payload.value === void 0) {
			if (def.innerType._zod.optin !== "defaulted") return payload;
			const result = def.innerType._zod.run({
				value: payload.value,
				issues: []
			}, ctx);
			if (result instanceof Promise) return result.then((result) => handleOptionalResult(payload, result));
			return handleOptionalResult(payload, result);
		}
		return def.innerType._zod.run(payload, ctx);
	};
});
const $ZodExactOptional = /*@__PURE__*/ $constructor("$ZodExactOptional", (inst, def) => {
	$ZodOptional.init(inst, def);
	defineLazyInternal(inst, "values", (zod) => zod.def.innerType._zod.values);
	defineLazyInternal(inst, "pattern", (zod) => zod.def.innerType._zod.pattern);
	inst._zod.parse = (payload, ctx) => {
		return def.innerType._zod.run(payload, ctx);
	};
});
const $ZodNullable = /*@__PURE__*/ $constructor("$ZodNullable", (inst, def) => {
	$ZodType.init(inst, def);
	defineLazyInternal(inst, "optin", (zod) => zod.def.innerType._zod.optin);
	defineLazyInternal(inst, "optout", (zod) => zod.def.innerType._zod.optout);
	defineLazyInternal(inst, "pattern", (zod) => {
		const pattern = zod.def.innerType._zod.pattern;
		return pattern ? new RegExp(`^(${cleanRegex(pattern.source)}|null)$`) : void 0;
	});
	defineLazyInternal(inst, "values", (zod) => {
		return zod.def.innerType._zod.values ? /* @__PURE__ */ new Set([...zod.def.innerType._zod.values, null]) : void 0;
	});
	inst._zod.parse = (payload, ctx) => {
		if (payload.value === null) return payload;
		return def.innerType._zod.run(payload, ctx);
	};
});
const $ZodDefault = /*@__PURE__*/ $constructor("$ZodDefault", (inst, def) => {
	$ZodType.init(inst, def);
	inst._zod.optin = "defaulted";
	defineLazyInternal(inst, "values", (zod) => zod.def.innerType._zod.values);
	inst._zod.parse = (payload, ctx) => {
		if (ctx.direction === "backward") return def.innerType._zod.run(payload, ctx);
		if (payload.value === void 0) {
			payload.value = def.defaultValue;
			/**
			* $ZodDefault returns the default value immediately in forward direction.
			* It doesn't pass the default value into the validator ("prefault"). There's no reason to pass the default value through validation. The validity of the default is enforced by TypeScript statically. Otherwise, it's the responsibility of the user to ensure the default is valid. In the case of pipes with divergent in/out types, you can specify the default on the `in` schema of your ZodPipe to set a "prefault" for the pipe.   */
			return payload;
		}
		const result = def.innerType._zod.run(payload, ctx);
		if (result instanceof Promise) return result.then((result) => handleDefaultResult(result, def));
		return handleDefaultResult(result, def);
	};
});
function handleDefaultResult(payload, def) {
	if (payload.value === void 0) payload.value = def.defaultValue;
	return payload;
}
const $ZodPrefault = /*@__PURE__*/ $constructor("$ZodPrefault", (inst, def) => {
	$ZodType.init(inst, def);
	inst._zod.optin = "defaulted";
	defineLazyInternal(inst, "values", (zod) => zod.def.innerType._zod.values);
	inst._zod.parse = (payload, ctx) => {
		if (ctx.direction === "backward") return def.innerType._zod.run(payload, ctx);
		if (payload.value === void 0) payload.value = def.defaultValue;
		return def.innerType._zod.run(payload, ctx);
	};
});
const $ZodNonOptional = /*@__PURE__*/ $constructor("$ZodNonOptional", (inst, def) => {
	$ZodType.init(inst, def);
	defineLazyInternal(inst, "values", (zod) => {
		const v = zod.def.innerType._zod.values;
		return v ? new Set([...v].filter((x) => x !== void 0)) : void 0;
	});
	inst._zod.parse = (payload, ctx) => {
		const result = def.innerType._zod.run(payload, ctx);
		if (result instanceof Promise) return result.then((result) => handleNonOptionalResult(result, inst));
		return handleNonOptionalResult(result, inst);
	};
});
function handleNonOptionalResult(payload, inst) {
	if (!payload.issues.length && payload.value === void 0) payload.issues.push({
		code: "invalid_type",
		expected: "nonoptional",
		input: payload.value,
		inst
	});
	return payload;
}
function handleCatchResult(payload, result, def, ctx) {
	if (!result.issues.length) {
		payload.value = result.value;
		if (result.memo) payload.memo = true;
		return payload;
	}
	payload.value = def.catchValue({
		...result,
		value: payload.value,
		error: { issues: result.issues.map((iss) => finalizeIssue(iss, ctx, config())) },
		input: payload.value
	});
	return payload;
}
const $ZodCatch = /*@__PURE__*/ $constructor("$ZodCatch", (inst, def) => {
	$ZodType.init(inst, def);
	defineLazyInternal(inst, "optin", (zod) => zod.def.innerType._zod.optin === "defaulted" ? "defaulted" : "optional");
	defineLazyInternal(inst, "optout", (zod) => zod.def.innerType._zod.optout);
	defineLazyInternal(inst, "values", (zod) => zod.def.innerType._zod.values);
	inst._zod.parse = (payload, ctx) => {
		if (ctx.direction === "backward") return def.innerType._zod.run(payload, ctx);
		const result = def.innerType._zod.run({
			value: payload.value,
			issues: []
		}, ctx);
		if (result instanceof Promise) return result.then((result) => handleCatchResult(payload, result, def, ctx));
		return handleCatchResult(payload, result, def, ctx);
	};
});
const $ZodPipe = /*@__PURE__*/ $constructor("$ZodPipe", (inst, def) => {
	$ZodType.init(inst, def);
	defineLazyInternal(inst, "values", (zod) => zod.def.in._zod.values);
	defineLazyInternal(inst, "optin", (zod) => zod.def.in._zod.optin);
	defineLazyInternal(inst, "optout", (zod) => zod.def.out._zod.optout);
	defineLazyInternal(inst, "propValues", (zod) => zod.def.in._zod.propValues);
	inst._zod.parse = (payload, ctx) => {
		if (ctx.direction === "backward") {
			const right = def.out._zod.run(payload, ctx);
			if (right instanceof Promise) return right.then((right) => handlePipeResult(right, def.in, ctx));
			return handlePipeResult(right, def.in, ctx);
		}
		const left = def.in._zod.run(payload, ctx);
		if (left instanceof Promise) return left.then((left) => handlePipeResult(left, def.out, ctx));
		return handlePipeResult(left, def.out, ctx);
	};
});
function handlePipeResult(left, next, ctx) {
	if (left.issues.some((iss) => iss.code !== "unrecognized_keys")) {
		left.aborted = true;
		return left;
	}
	return next._zod.run({
		value: left.value,
		issues: left.issues
	}, ctx);
}
const $ZodReadonly = /*@__PURE__*/ $constructor("$ZodReadonly", (inst, def) => {
	$ZodType.init(inst, def);
	defineLazyInternal(inst, "propValues", (zod) => zod.def.innerType._zod.propValues);
	defineLazyInternal(inst, "values", (zod) => zod.def.innerType._zod.values);
	defineLazyInternal(inst, "optin", (zod) => zod.def.innerType?._zod?.optin);
	defineLazyInternal(inst, "optout", (zod) => zod.def.innerType?._zod?.optout);
	inst._zod.parse = (payload, ctx) => {
		if (ctx.direction === "backward") return def.innerType._zod.run(payload, ctx);
		const result = def.innerType._zod.run(payload, ctx);
		if (result instanceof Promise) return result.then(handleReadonlyResult);
		return handleReadonlyResult(result);
	};
});
function handleReadonlyResult(payload) {
	if (!payload.memo) payload.value = Object.freeze(payload.value);
	return payload;
}
const $ZodCustom = /*@__PURE__*/ $constructor("$ZodCustom", (inst, def) => {
	$ZodCheck.init(inst, def);
	$ZodType.init(inst, def);
	inst._zod.parse = (payload, _) => {
		return payload;
	};
	inst._zod.check = (payload) => {
		const input = payload.value;
		const r = def.fn(input);
		if (r instanceof Promise) return r.then((r) => handleRefineResult(r, payload, input, inst));
		handleRefineResult(r, payload, input, inst);
	};
});
function handleRefineResult(result, payload, input, inst) {
	if (!result) {
		const _iss = {
			code: "custom",
			input,
			inst,
			path: [...inst._zod.def.path ?? []],
			continue: !inst._zod.def.abort
		};
		if (inst._zod.def.params) _iss.params = inst._zod.def.params;
		payload.issues.push(issue(_iss));
	}
}
//#endregion
//#region ../../node_modules/.pnpm/zod@4.6.7/node_modules/zod/v4/core/memoizer.js
var $ZodCyclicError = class extends Error {
	constructor() {
		super(`Cannot parse a reference cycle that closes through a transform`);
		this.name = "ZodCyclicError";
	}
};
/** Keyed off the context object every schema in one parse call already shares. */
const STATE = "~memo";
const NO_ISSUES = [];
function isRef(value) {
	return value !== null && typeof value === "object";
}
function cloneIssues(issues) {
	return issues.map((iss) => iss.path ? {
		...iss,
		path: iss.path.slice()
	} : { ...iss });
}
const recursive = /*@__PURE__*/ new WeakMap();
/** What the walk established, in order of certainty: ordered so the strongest answer among children wins. */
const NONE = 0;
const ASSUMED = 1;
const PROVEN = 2;
/** Whether this schema's subtree contains a cycle, so one parse can re-enter it. */
function isRecursive(inst, stack, resolve) {
	const cached = recursive.get(inst);
	if (cached !== void 0) return cached ? PROVEN : NONE;
	if (stack.has(inst)) return PROVEN;
	stack.add(inst);
	let result = NONE;
	const check = (child) => {
		if (result !== PROVEN && child?._zod) {
			const answer = isRecursive(child, stack, resolve);
			if (answer > result) result = answer;
		}
	};
	const shape = (sh, spread) => {
		let answer = NONE;
		for (const key of Reflect.ownKeys(sh)) {
			const desc = Object.getOwnPropertyDescriptor(sh, key);
			if (spread && !desc.enumerable) continue;
			const child = desc.get ? ASSUMED : desc.value?._zod ? isRecursive(desc.value, stack, resolve) : NONE;
			if (child > answer) answer = child;
		}
		return answer;
	};
	const merge = (answer) => {
		if (answer > result) result = answer;
	};
	const def = inst._zod.def;
	switch (def.type) {
		case "object": {
			const raw = rawShape(def);
			merge(raw ? shape(raw, true) : ASSUMED);
			check(def.catchall);
			break;
		}
		case "array":
			check(def.element);
			break;
		case "tuple":
			for (const el of def.items) check(el);
			check(def.rest);
			break;
		case "record":
		case "map":
			check(def.keyType);
			check(def.valueType);
			break;
		case "set":
			check(def.valueType);
			break;
		case "union":
			for (const el of def.options) check(el);
			break;
		case "intersection":
			check(def.left);
			check(def.right);
			break;
		case "optional":
		case "nullable":
		case "default":
		case "prefault":
		case "catch":
		case "readonly":
		case "nonoptional":
		case "promise":
		case "success":
			check(def.innerType);
			break;
		case "pipe":
			check(def.in);
			check(def.out);
			break;
		case "function":
			check(def.input);
			check(def.output);
			break;
		case "lazy": {
			const inner = def._cachedInner ?? (resolve ? inst._zod.innerType : void 0);
			merge(inner ? isRecursive(inner, stack, false) : ASSUMED);
			break;
		}
		case "template_literal":
		case "string":
		case "number":
		case "int":
		case "boolean":
		case "bigint":
		case "symbol":
		case "undefined":
		case "null":
		case "void":
		case "never":
		case "any":
		case "unknown":
		case "date":
		case "nan":
		case "enum":
		case "literal":
		case "file":
		case "transform":
		case "custom": break;
		default: for (const key in def) {
			const desc = Object.getOwnPropertyDescriptor(def, key);
			if (!desc || desc.get) continue;
			const value = desc.value;
			if (!value || typeof value !== "object") continue;
			if (value._zod) check(value);
			else if (Array.isArray(value)) for (const el of value) check(el);
		}
	}
	stack.delete(inst);
	return settle(inst, result);
}
/** An assumed answer must not outlive the resolution that settles it, so only a certain one is cached. */
function settle(inst, answer) {
	if (answer !== ASSUMED) recursive.set(inst, answer === PROVEN);
	return answer;
}
function bucketFor(state, inst) {
	let bucket = state.buckets.get(inst);
	if (!bucket) {
		bucket = /* @__PURE__ */ new WeakMap();
		state.buckets.set(inst, bucket);
	}
	return bucket;
}
let handoff;
const open = [];
const memo = {
	alloc(_inst, payload, empty) {
		const bucket = handoff;
		if (!bucket) return empty;
		handoff = void 0;
		const entry = {
			value: empty,
			issues: null
		};
		bucket.set(payload.value, entry);
		open.push(entry);
		return empty;
	},
	guard(inst) {
		var _a;
		(_a = inst._zod).deferred ?? (_a.deferred = []);
		inst._zod.deferred.push(() => {
			const base = inst._zod.parse;
			const wrapped = (payload, ctx) => {
				if (ctx.direction !== "backward" && isBackEdge(ctx, payload.value)) throw new $ZodCyclicError();
				return base(payload, ctx);
			};
			inst._zod.parse = wrapped;
			if (inst._zod.run === base) inst._zod.run = wrapped;
		});
	},
	attach(inst) {
		var _a;
		let isRecursiveInst;
		let rechecked = false;
		let lastCtx;
		let lastBucket;
		(_a = inst._zod).deferred ?? (_a.deferred = []);
		inst._zod.deferred.push(() => {
			const base = inst._zod.parse;
			const wrapped = (payload, ctx) => {
				if (isRecursiveInst === void 0) {
					const walked = isRecursive(inst, /* @__PURE__ */ new Set(), false);
					if (walked === NONE) {
						inst._zod.parse = base;
						if (inst._zod.run === wrapped) inst._zod.run = base;
						return base(payload, ctx);
					}
					if (walked === PROVEN || rechecked) isRecursiveInst = true;
					else rechecked = true;
				}
				const input = payload.value;
				if (!isRef(input)) return base(payload, ctx);
				let state = ctx[STATE];
				if (!state) {
					state = {
						buckets: /* @__PURE__ */ new WeakMap(),
						backEdges: void 0
					};
					ctx[STATE] = state;
				}
				let bucket;
				if (lastCtx === ctx) bucket = lastBucket;
				else {
					bucket = bucketFor(state, inst);
					lastCtx = ctx;
					lastBucket = bucket;
				}
				const hit = bucket.get(input);
				if (hit) {
					payload.value = hit.value;
					if (hit.issues) {
						if (hit.issues.length) payload.issues.push(...cloneIssues(hit.issues));
					} else {
						payload.memo = true;
						state.backEdges ?? (state.backEdges = /* @__PURE__ */ new WeakSet());
						state.backEdges.add(hit.value);
					}
					return payload;
				}
				handoff = bucket;
				const depth = open.length;
				const result = base(payload, ctx);
				handoff = void 0;
				const entry = open.length > depth ? open.pop() : void 0;
				if (result instanceof Promise) return result.then((r) => {
					if (entry) entry.issues = r.issues.length ? cloneIssues(r.issues) : NO_ISSUES;
					return r;
				});
				if (entry) entry.issues = result.issues.length ? cloneIssues(result.issues) : NO_ISSUES;
				return result;
			};
			inst._zod.parse = wrapped;
			if (inst._zod.run === base) inst._zod.run = wrapped;
		});
	}
};
/** The memoizer that gives containers cycle support. `zod` installs it by default; `zod/mini` opts in with `config({ memoizer: memoizer() })`. */
function memoizer() {
	return memo;
}
/** Whether this value is a node a back-edge resolved to before it finished. */
function isBackEdge(ctx, value) {
	const backEdges = ctx[STATE]?.backEdges;
	return backEdges !== void 0 && isRef(value) && backEdges.has(value);
}
//#endregion
//#region ../../node_modules/.pnpm/zod@4.6.7/node_modules/zod/v4/locales/en.js
const error = () => {
	const Sizable = {
		string: {
			unit: "characters",
			verb: "to have"
		},
		file: {
			unit: "bytes",
			verb: "to have"
		},
		array: {
			unit: "items",
			verb: "to have"
		},
		set: {
			unit: "items",
			verb: "to have"
		},
		map: {
			unit: "entries",
			verb: "to have"
		}
	};
	function getSizing(origin) {
		return Sizable[origin] ?? null;
	}
	const FormatDictionary = {
		regex: "input",
		email: "email address",
		url: "URL",
		emoji: "emoji",
		uuid: "UUID",
		uuidv4: "UUIDv4",
		uuidv6: "UUIDv6",
		nanoid: "nanoid",
		guid: "GUID",
		cuid: "cuid",
		cuid2: "cuid2",
		ulid: "ULID",
		xid: "XID",
		ksuid: "KSUID",
		datetime: "ISO datetime",
		date: "ISO date",
		time: "ISO time",
		duration: "ISO duration",
		ipv4: "IPv4 address",
		ipv6: "IPv6 address",
		mac: "MAC address",
		cidrv4: "IPv4 range",
		cidrv6: "IPv6 range",
		base64: "base64-encoded string",
		base64url: "base64url-encoded string",
		json_string: "JSON string",
		e164: "E.164 number",
		currency_code: "currency code",
		credit_card: "credit card number",
		iban: "IBAN",
		jwt: "JWT",
		template_literal: "input"
	};
	const TypeDictionary = { nan: "NaN" };
	function getTypeName(type, input) {
		if (type === "number" && typeof input === "number" && !Number.isFinite(input)) return String(input);
		return TypeDictionary[type] ?? type;
	}
	return (issue) => {
		switch (issue.code) {
			case "invalid_type": return `Invalid input: expected ${getTypeName(issue.expected)}, received ${getTypeName(parsedType(issue.input), issue.input)}`;
			case "invalid_value":
				if (issue.values.length === 1) return `Invalid input: expected ${stringifyPrimitive(issue.values[0])}`;
				return `Invalid option: expected one of ${joinValues(issue.values, "|")}`;
			case "too_big": {
				const adj = issue.exact ? "exactly " : issue.inclusive ? "<=" : "<";
				const sizing = getSizing(issue.origin);
				if (sizing) return `Too big: expected ${issue.origin ?? "value"} to have ${adj}${issue.maximum.toString()} ${sizing.unit ?? "elements"}`;
				return `Too big: expected ${issue.origin ?? "value"} to be ${adj}${issue.maximum.toString()}`;
			}
			case "too_small": {
				const adj = issue.exact ? "exactly " : issue.inclusive ? ">=" : ">";
				const sizing = getSizing(issue.origin);
				if (sizing) return `Too small: expected ${issue.origin} to have ${adj}${issue.minimum.toString()} ${sizing.unit}`;
				return `Too small: expected ${issue.origin} to be ${adj}${issue.minimum.toString()}`;
			}
			case "invalid_format": {
				const _issue = issue;
				if (_issue.format === "starts_with") return `Invalid string: must start with "${_issue.prefix}"`;
				if (_issue.format === "ends_with") return `Invalid string: must end with "${_issue.suffix}"`;
				if (_issue.format === "includes") return `Invalid string: must include "${_issue.includes}"`;
				if (_issue.format === "regex") return `Invalid string: must match pattern ${_issue.pattern}`;
				return `Invalid ${FormatDictionary[_issue.format] ?? issue.format}`;
			}
			case "not_multiple_of": return `Invalid number: must be a multiple of ${issue.divisor}`;
			case "unrecognized_keys": return `Unrecognized key${issue.keys.length > 1 ? "s" : ""}: ${joinValues(issue.keys, ", ")}`;
			case "invalid_key": return `Invalid key in ${issue.origin}`;
			case "invalid_union":
				if (issue.options && Array.isArray(issue.options) && issue.options.length > 0) return `Invalid discriminator value. Expected ${issue.options.map((o) => `'${o}'`).join(" | ")}`;
				if (issue.inclusive === false) return "Invalid input: more than one option matched";
				return "Invalid input";
			case "invalid_element": return `Invalid value in ${issue.origin}`;
			default: return `Invalid input`;
		}
	};
};
function en_default() {
	return { localeError: error() };
}
//#endregion
//#region ../../node_modules/.pnpm/zod@4.6.7/node_modules/zod/v4/core/registries.js
var _a;
var $ZodRegistry = class {
	constructor() {
		this._map = /* @__PURE__ */ new WeakMap();
		this._idmap = /* @__PURE__ */ new Map();
	}
	add(schema, ..._meta) {
		const meta = _meta[0];
		this._map.set(schema, meta);
		if (meta && typeof meta === "object" && "id" in meta) this._idmap.set(meta.id, schema);
		return this;
	}
	clear() {
		this._map = /* @__PURE__ */ new WeakMap();
		this._idmap = /* @__PURE__ */ new Map();
		return this;
	}
	remove(schema) {
		const meta = this._map.get(schema);
		if (meta && typeof meta === "object" && "id" in meta) this._idmap.delete(meta.id);
		this._map.delete(schema);
		return this;
	}
	get(schema) {
		const p = schema._zod.parent;
		if (p) {
			const pm = { ...this.get(p) ?? {} };
			delete pm.id;
			const f = {
				...pm,
				...this._map.get(schema)
			};
			return Object.keys(f).length ? f : void 0;
		}
		return this._map.get(schema);
	}
	has(schema) {
		return this._map.has(schema);
	}
};
function registry() {
	return new $ZodRegistry();
}
(_a = globalThis).__zod_globalRegistry ?? (_a.__zod_globalRegistry = registry());
const globalRegistry = globalThis.__zod_globalRegistry;
//#endregion
//#region ../../node_modules/.pnpm/zod@4.6.7/node_modules/zod/v4/core/api.js
function snapshotChecks(def) {
	if (def.checks) def.checks = [...def.checks];
	return def;
}
// @__NO_SIDE_EFFECTS__
function _string(Class, params) {
	return new Class(snapshotChecks({
		type: "string",
		...normalizeParams(params)
	}));
}
// @__NO_SIDE_EFFECTS__
function _email(Class, params) {
	return new Class({
		type: "string",
		format: "email",
		check: "string_format",
		abort: false,
		...normalizeParams(params)
	});
}
// @__NO_SIDE_EFFECTS__
function _guid(Class, params) {
	return new Class({
		type: "string",
		format: "guid",
		check: "string_format",
		abort: false,
		...normalizeParams(params)
	});
}
// @__NO_SIDE_EFFECTS__
function _uuid(Class, params) {
	return new Class({
		type: "string",
		format: "uuid",
		check: "string_format",
		abort: false,
		...normalizeParams(params)
	});
}
// @__NO_SIDE_EFFECTS__
function _uuidv4(Class, params) {
	return new Class({
		type: "string",
		format: "uuid",
		check: "string_format",
		abort: false,
		version: "v4",
		...normalizeParams(params)
	});
}
// @__NO_SIDE_EFFECTS__
function _uuidv6(Class, params) {
	return new Class({
		type: "string",
		format: "uuid",
		check: "string_format",
		abort: false,
		version: "v6",
		...normalizeParams(params)
	});
}
// @__NO_SIDE_EFFECTS__
function _uuidv7(Class, params) {
	return new Class({
		type: "string",
		format: "uuid",
		check: "string_format",
		abort: false,
		version: "v7",
		...normalizeParams(params)
	});
}
// @__NO_SIDE_EFFECTS__
function _url(Class, params) {
	return new Class({
		type: "string",
		format: "url",
		check: "string_format",
		abort: false,
		...normalizeParams(params)
	});
}
// @__NO_SIDE_EFFECTS__
function _emoji(Class, params) {
	return new Class({
		type: "string",
		format: "emoji",
		check: "string_format",
		abort: false,
		...normalizeParams(params)
	});
}
// @__NO_SIDE_EFFECTS__
function _nanoid(Class, params) {
	return new Class({
		type: "string",
		format: "nanoid",
		check: "string_format",
		abort: false,
		...normalizeParams(params)
	});
}
/**
* @deprecated CUID v1 is deprecated by its authors due to information leakage
* (timestamps embedded in the id). Use {@link _cuid2} instead.
* See https://github.com/paralleldrive/cuid.
*/
// @__NO_SIDE_EFFECTS__
function _cuid(Class, params) {
	return new Class({
		type: "string",
		format: "cuid",
		check: "string_format",
		abort: false,
		...normalizeParams(params)
	});
}
// @__NO_SIDE_EFFECTS__
function _cuid2(Class, params) {
	return new Class({
		type: "string",
		format: "cuid2",
		check: "string_format",
		abort: false,
		...normalizeParams(params)
	});
}
// @__NO_SIDE_EFFECTS__
function _ulid(Class, params) {
	return new Class({
		type: "string",
		format: "ulid",
		check: "string_format",
		abort: false,
		...normalizeParams(params)
	});
}
// @__NO_SIDE_EFFECTS__
function _xid(Class, params) {
	return new Class({
		type: "string",
		format: "xid",
		check: "string_format",
		abort: false,
		...normalizeParams(params)
	});
}
// @__NO_SIDE_EFFECTS__
function _ksuid(Class, params) {
	return new Class({
		type: "string",
		format: "ksuid",
		check: "string_format",
		abort: false,
		...normalizeParams(params)
	});
}
// @__NO_SIDE_EFFECTS__
function _ipv4(Class, params) {
	return new Class({
		type: "string",
		format: "ipv4",
		check: "string_format",
		abort: false,
		...normalizeParams(params)
	});
}
// @__NO_SIDE_EFFECTS__
function _ipv6(Class, params) {
	return new Class({
		type: "string",
		format: "ipv6",
		check: "string_format",
		abort: false,
		...normalizeParams(params)
	});
}
// @__NO_SIDE_EFFECTS__
function _cidrv4(Class, params) {
	return new Class({
		type: "string",
		format: "cidrv4",
		check: "string_format",
		abort: false,
		...normalizeParams(params)
	});
}
// @__NO_SIDE_EFFECTS__
function _cidrv6(Class, params) {
	return new Class({
		type: "string",
		format: "cidrv6",
		check: "string_format",
		abort: false,
		...normalizeParams(params)
	});
}
// @__NO_SIDE_EFFECTS__
function _base64(Class, params) {
	return new Class({
		type: "string",
		format: "base64",
		check: "string_format",
		abort: false,
		...normalizeParams(params)
	});
}
// @__NO_SIDE_EFFECTS__
function _base64url(Class, params) {
	return new Class({
		type: "string",
		format: "base64url",
		check: "string_format",
		abort: false,
		...normalizeParams(params)
	});
}
// @__NO_SIDE_EFFECTS__
function _e164(Class, params) {
	return new Class({
		type: "string",
		format: "e164",
		check: "string_format",
		abort: false,
		...normalizeParams(params)
	});
}
// @__NO_SIDE_EFFECTS__
function _jwt(Class, params) {
	return new Class({
		type: "string",
		format: "jwt",
		check: "string_format",
		abort: false,
		...normalizeParams(params)
	});
}
// @__NO_SIDE_EFFECTS__
function _isoDateTime(Class, params) {
	return new Class({
		type: "string",
		format: "datetime",
		check: "string_format",
		offset: false,
		local: false,
		precision: null,
		...normalizeParams(params)
	});
}
// @__NO_SIDE_EFFECTS__
function _isoDate(Class, params) {
	return new Class({
		type: "string",
		format: "date",
		check: "string_format",
		...normalizeParams(params)
	});
}
// @__NO_SIDE_EFFECTS__
function _isoTime(Class, params) {
	return new Class({
		type: "string",
		format: "time",
		check: "string_format",
		precision: null,
		...normalizeParams(params)
	});
}
// @__NO_SIDE_EFFECTS__
function _isoDuration(Class, params) {
	return new Class({
		type: "string",
		format: "duration",
		check: "string_format",
		...normalizeParams(params)
	});
}
// @__NO_SIDE_EFFECTS__
function _number(Class, params) {
	return new Class(snapshotChecks({
		type: "number",
		checks: [],
		...normalizeParams(params)
	}));
}
// @__NO_SIDE_EFFECTS__
function _int(Class, params) {
	return new Class({
		type: "number",
		check: "number_format",
		abort: false,
		format: "safeint",
		...normalizeParams(params)
	});
}
// @__NO_SIDE_EFFECTS__
function _unknown(Class) {
	return new Class({ type: "unknown" });
}
// @__NO_SIDE_EFFECTS__
function _never(Class, params) {
	return new Class({
		type: "never",
		...normalizeParams(params)
	});
}
// @__NO_SIDE_EFFECTS__
function _lt(value, params) {
	return new $ZodCheckLessThan({
		check: "less_than",
		...normalizeParams(params),
		value,
		inclusive: false
	});
}
// @__NO_SIDE_EFFECTS__
function _lte(value, params) {
	return new $ZodCheckLessThan({
		check: "less_than",
		...normalizeParams(params),
		value,
		inclusive: true
	});
}
// @__NO_SIDE_EFFECTS__
function _gt(value, params) {
	return new $ZodCheckGreaterThan({
		check: "greater_than",
		...normalizeParams(params),
		value,
		inclusive: false
	});
}
// @__NO_SIDE_EFFECTS__
function _gte(value, params) {
	return new $ZodCheckGreaterThan({
		check: "greater_than",
		...normalizeParams(params),
		value,
		inclusive: true
	});
}
// @__NO_SIDE_EFFECTS__
function _multipleOf(value, params) {
	return new $ZodCheckMultipleOf({
		check: "multiple_of",
		...normalizeParams(params),
		value
	});
}
// @__NO_SIDE_EFFECTS__
function _maxLength(maximum, params) {
	return new $ZodCheckMaxLength({
		check: "max_length",
		...normalizeParams(params),
		maximum
	});
}
// @__NO_SIDE_EFFECTS__
function _minLength(minimum, params) {
	return new $ZodCheckMinLength({
		check: "min_length",
		...normalizeParams(params),
		minimum
	});
}
// @__NO_SIDE_EFFECTS__
function _length(length, params) {
	return new $ZodCheckLengthEquals({
		check: "length_equals",
		...normalizeParams(params),
		length
	});
}
// @__NO_SIDE_EFFECTS__
function _regex(pattern, params) {
	return new $ZodCheckRegex({
		check: "string_format",
		format: "regex",
		...normalizeParams(params),
		pattern
	});
}
// @__NO_SIDE_EFFECTS__
function _lowercase(params) {
	return new $ZodCheckLowerCase({
		check: "string_format",
		format: "lowercase",
		...normalizeParams(params)
	});
}
// @__NO_SIDE_EFFECTS__
function _uppercase(params) {
	return new $ZodCheckUpperCase({
		check: "string_format",
		format: "uppercase",
		...normalizeParams(params)
	});
}
// @__NO_SIDE_EFFECTS__
function _includes(includes, params) {
	return new $ZodCheckIncludes({
		check: "string_format",
		format: "includes",
		...normalizeParams(params),
		includes
	});
}
// @__NO_SIDE_EFFECTS__
function _startsWith(prefix, params) {
	return new $ZodCheckStartsWith({
		check: "string_format",
		format: "starts_with",
		...normalizeParams(params),
		prefix
	});
}
// @__NO_SIDE_EFFECTS__
function _endsWith(suffix, params) {
	return new $ZodCheckEndsWith({
		check: "string_format",
		format: "ends_with",
		...normalizeParams(params),
		suffix
	});
}
// @__NO_SIDE_EFFECTS__
function _overwrite(tx) {
	return new $ZodCheckOverwrite({
		check: "overwrite",
		tx
	});
}
// @__NO_SIDE_EFFECTS__
function _normalize(form) {
	return /* @__PURE__ */ _overwrite((input) => input.normalize(form));
}
// @__NO_SIDE_EFFECTS__
function _trim() {
	return /* @__PURE__ */ _overwrite((input) => input.trim());
}
// @__NO_SIDE_EFFECTS__
function _toLowerCase() {
	return /* @__PURE__ */ _overwrite((input) => input.toLowerCase());
}
// @__NO_SIDE_EFFECTS__
function _toUpperCase() {
	return /* @__PURE__ */ _overwrite((input) => input.toUpperCase());
}
// @__NO_SIDE_EFFECTS__
function _slugify() {
	return /* @__PURE__ */ _overwrite((input) => slugify(input));
}
// @__NO_SIDE_EFFECTS__
function _array(Class, element, params) {
	return new Class({
		type: "array",
		element,
		...normalizeParams(params)
	});
}
// @__NO_SIDE_EFFECTS__
function _custom(Class, fn, _params) {
	const norm = normalizeParams(_params);
	norm.abort ?? (norm.abort = true);
	return new Class({
		type: "custom",
		check: "custom",
		fn,
		...norm
	});
}
// @__NO_SIDE_EFFECTS__
function _refine(Class, fn, _params) {
	return new Class({
		type: "custom",
		check: "custom",
		fn,
		...normalizeParams(_params)
	});
}
// @__NO_SIDE_EFFECTS__
function _superRefine(fn, params) {
	const ch = /* @__PURE__ */ _check((payload) => {
		payload.addIssue = (issue$2) => {
			if (typeof issue$2 === "string") payload.issues.push(issue(issue$2, payload.value, ch._zod.def));
			else {
				const _issue = issue$2;
				if (_issue.fatal) _issue.continue = false;
				_issue.code ?? (_issue.code = "custom");
				if (!("input" in _issue)) _issue.input = payload.value;
				_issue.inst ?? (_issue.inst = ch);
				_issue.continue ?? (_issue.continue = !ch._zod.def.abort);
				payload.issues.push(issue(_issue));
			}
		};
		return fn(payload.value, payload);
	}, params);
	return ch;
}
// @__NO_SIDE_EFFECTS__
function _check(fn, params) {
	const ch = new $ZodCheck({
		check: "custom",
		...normalizeParams(params)
	});
	ch._zod.check = fn;
	return ch;
}
//#endregion
//#region ../../node_modules/.pnpm/zod@4.6.7/node_modules/zod/v4/core/to-json-schema.js
function assignProps(target, ...sources) {
	for (const source of sources) for (const key of Reflect.ownKeys(source)) if (Object.prototype.propertyIsEnumerable.call(source, key)) assignProp(target, key, source[key]);
	return target;
}
function initializeContext(params) {
	let target = params?.target ?? "draft-2020-12";
	if (target === "draft-4") target = "draft-04";
	if (target === "draft-7") target = "draft-07";
	return {
		processors: params.processors ?? {},
		metadataRegistry: params?.metadata ?? globalRegistry,
		target,
		unrepresentable: params?.unrepresentable ?? "throw",
		override: params?.override ?? (() => {}),
		io: params?.io ?? "output",
		counter: 0,
		seen: /* @__PURE__ */ new Map(),
		sharedDefsExtractedFor: void 0,
		sharedEmitDoneFor: void 0,
		cycles: params?.cycles ?? "ref",
		reused: params?.reused ?? "inline",
		intersections: [],
		deferred: [],
		external: params?.external ?? void 0
	};
}
/**
* Applies the `unrepresentable` setting at a site that has no JSON Schema equivalent. Throws
* `message` unless the setting (or the handler's return value) says otherwise. Returns `true` if a
* custom JSON Schema was written into `json`, in which case the caller must not write its own.
*/
function handleUnrepresentable(schema, ctx, json, params, message) {
	const result = typeof ctx.unrepresentable === "function" ? ctx.unrepresentable({
		zodSchema: schema,
		path: params.path,
		message
	}) : ctx.unrepresentable;
	if (result === "any") return false;
	if (result === void 0 || result === "throw") throw new Error(message);
	Object.assign(json, result);
	return true;
}
function processSchema(schema, ctx, _params = {
	path: [],
	schemaPath: []
}) {
	var _a;
	const def = schema._zod.def;
	const seen = ctx.seen.get(schema);
	if (seen) {
		seen.count++;
		if (_params.schemaPath.includes(schema)) seen.cycle = _params.path;
		return seen.schema;
	}
	const result = {
		schema: {},
		count: 1,
		cycle: void 0,
		path: _params.path
	};
	ctx.seen.set(schema, result);
	ctx.sharedDefsExtractedFor = void 0;
	ctx.sharedEmitDoneFor = void 0;
	const overrideSchema = schema._zod.toJSONSchema?.();
	if (overrideSchema) result.schema = overrideSchema;
	else {
		const params = {
			..._params,
			schemaPath: [..._params.schemaPath, schema],
			path: _params.path
		};
		if (schema._zod.processJSONSchema) schema._zod.processJSONSchema(ctx, result.schema, params);
		else {
			const _json = result.schema;
			const processor = ctx.processors[def.type];
			if (!processor) throw new Error(`[toJSONSchema]: Non-representable type encountered: ${def.type}`);
			processor(schema, ctx, _json, params);
		}
		const parent = schema._zod.parent;
		if (parent) {
			if (!result.ref) result.ref = parent;
			processSchema(parent, ctx, params);
			ctx.seen.get(parent).isParent = true;
		}
	}
	const meta = ctx.metadataRegistry.get(schema);
	if (meta) assignProps(result.schema, meta);
	if (ctx.io === "input" && isTransforming(schema)) {
		delete result.schema.examples;
		delete result.schema.default;
	}
	if (ctx.io === "input" && "_prefault" in result.schema) (_a = result.schema).default ?? (_a.default = result.schema._prefault);
	delete result.schema._prefault;
	return ctx.seen.get(schema).schema;
}
function encodeJSONPointerSegment(segment) {
	return segment.replace(/~/g, "~0").replace(/\//g, "~1");
}
function extractDefs(ctx, schema) {
	const root = ctx.seen.get(schema);
	if (!root) throw new Error("Unprocessed schema. This is a bug in Zod.");
	if (ctx.external && ctx.sharedDefsExtractedFor === ctx.external) return;
	const idToSchema = /* @__PURE__ */ new Map();
	for (const entry of ctx.seen.entries()) {
		const id = ctx.metadataRegistry.get(entry[0])?.id;
		if (id) {
			const existing = idToSchema.get(id);
			if (existing && existing !== entry[0]) throw new Error(`Duplicate schema id "${id}" detected during JSON Schema conversion. Two different schemas cannot share the same id when converted together.`);
			idToSchema.set(id, entry[0]);
		}
	}
	const makeURI = (entry) => {
		const defsSegment = ctx.target === "draft-2020-12" ? "$defs" : "definitions";
		if (ctx.external) {
			const externalId = ctx.external.registry.get(entry[0])?.id;
			const uriGenerator = ctx.external.uri ?? ((id) => id);
			if (externalId) return { ref: uriGenerator(externalId) };
			const id = entry[1].defId ?? entry[1].schema.id ?? `schema${ctx.counter++}`;
			entry[1].defId = id;
			return {
				defId: id,
				ref: `${uriGenerator("__shared")}#/${defsSegment}/${encodeJSONPointerSegment(id)}`
			};
		}
		const uriPrefix = `#`;
		const defUriPrefix = `${uriPrefix}/${defsSegment}/`;
		if (entry[1] === root && !entry[1].schema.id) return { ref: uriPrefix };
		const defId = entry[1].schema.id ?? `__schema${ctx.counter++}`;
		return {
			defId,
			ref: defUriPrefix + encodeJSONPointerSegment(defId)
		};
	};
	const extractToDef = (entry) => {
		if (entry[1].schema.$ref) return;
		const seen = entry[1];
		const { ref, defId } = makeURI(entry);
		seen.def = { ...seen.schema };
		if (defId) seen.defId = defId;
		const schema = seen.schema;
		for (const key in schema) delete schema[key];
		schema.$ref = ref;
	};
	if (ctx.cycles === "throw") for (const entry of ctx.seen.entries()) {
		const seen = entry[1];
		if (seen.cycle) throw new Error(`Cycle detected: #/${seen.cycle?.join("/")}/<root>

Set the \`cycles\` parameter to \`"ref"\` to resolve cyclical schemas with defs.`);
	}
	for (const entry of ctx.seen.entries()) {
		const seen = entry[1];
		if (schema === entry[0]) {
			extractToDef(entry);
			continue;
		}
		if (ctx.external) {
			const ext = ctx.external.registry.get(entry[0])?.id;
			if (schema !== entry[0] && ext) {
				extractToDef(entry);
				continue;
			}
		}
		if (ctx.metadataRegistry.get(entry[0])?.id) {
			extractToDef(entry);
			continue;
		}
		if (seen.cycle) {
			extractToDef(entry);
			continue;
		}
		if (seen.count > 1) {
			if (ctx.reused === "ref") extractToDef(entry);
		}
	}
	if (ctx.external) ctx.sharedDefsExtractedFor = ctx.external;
}
/** Rewrites `anyOf: [{type: "a"}, {type: "b"}]` to `type: ["a", "b"]`, which every JSON Schema draft treats as equivalent and most consumers render far better for the nullable case. Only branches that are a bare type assertion qualify — anything carrying a constraint, `$ref`, `const` or metadata is left alone. Runs after `flattenRef`, so a branch an override decorated or `$defs` extraction turned into a `$ref` is no longer bare and correctly stays in `anyOf`. `oneOf` is excluded: `integer` and `number` overlap, so "exactly one" and "at least one" are not the same there. OpenAPI 3.0 is excluded: its `type` must be a single string. */
function compactTypeUnion(schema) {
	const options = schema.anyOf;
	if (!Array.isArray(options) || options.length === 0 || schema.type !== void 0) return;
	const types = [];
	for (const option of options) {
		if (!option || typeof option !== "object") return;
		compactTypeUnion(option);
		const keys = Object.keys(option);
		if (keys.length !== 1 || keys[0] !== "type") return;
		const type = option.type;
		for (const member of Array.isArray(type) ? type : [type]) {
			if (typeof member !== "string") return;
			if (!types.includes(member)) types.push(member);
		}
	}
	delete schema.anyOf;
	schema.type = types.length === 1 ? types[0] : types;
}
/** Keywords `foldIntersection` knows how to combine. Anything else — `$ref`, `patternProperties`,
* an annotation like `description` — makes a member unfoldable, so a constraint this does not
* understand leaves the `allOf` alone instead of being silently dropped or misattributed. */
const FOLDABLE_KEYS = /* @__PURE__ */ new Set([
	"type",
	"properties",
	"required",
	"additionalProperties"
]);
const UNION_KEYS = ["oneOf", "anyOf"];
/** A member's constraint on a key it does not declare itself. A `catchall` states one; `false`, an absent `additionalProperties`, and the empty schema a loose object emits state nothing. */
function undeclaredConstraint(member) {
	const extra = member.additionalProperties;
	if (extra === void 0 || extra === false || typeof extra !== "object" || extra === null) return null;
	return Object.keys(extra).length ? extra : null;
}
/** Combines object members into the single object they describe together, or returns `null` if any of them carries a keyword outside {@link FOLDABLE_KEYS}. */
function foldObjects(members) {
	const objects = [];
	for (const member of members) {
		if (typeof member !== "object" || member.type !== "object") return null;
		for (const key in member) if (!FOLDABLE_KEYS.has(key)) return null;
		objects.push(member);
	}
	const properties = {};
	const required = /* @__PURE__ */ new Set();
	for (const object of objects) {
		for (const key in object.properties) {
			if (Object.prototype.hasOwnProperty.call(properties, key)) continue;
			const parts = [];
			for (const other of objects) {
				const part = other.properties?.[key] ?? undeclaredConstraint(other);
				if (part === null || part === void 0) continue;
				if (!parts.some((seen) => JSON.stringify(seen) === JSON.stringify(part))) parts.push(part);
			}
			assignProp(properties, key, parts.length === 1 ? parts[0] : foldObjects(parts) ?? { allOf: parts });
		}
		for (const key of object.required ?? []) required.add(key);
	}
	const folded = {
		type: "object",
		properties
	};
	if (required.size) folded.required = [...required];
	if (objects.every((object) => object.additionalProperties === false)) folded.additionalProperties = false;
	else {
		const constraints = [];
		for (const object of objects) {
			const constraint = undeclaredConstraint(object);
			if (constraint && !constraints.some((seen) => JSON.stringify(seen) === JSON.stringify(constraint))) constraints.push(constraint);
		}
		if (constraints.length === 1) folded.additionalProperties = constraints[0];
		else if (constraints.length > 1) folded.additionalProperties = { allOf: constraints };
	}
	return folded;
}
/** `additionalProperties` in an `allOf` member sees only that member's own `properties`, so two
* closed object members reject each other's keys and the schema validates nothing. Zod's parser
* pools the key sets instead — `handleIntersectionResults` reports a key as unrecognized only when
* *every* side rejects it — so the emitted schema has to pool them too, and folding the members
* into one object is the encoding that says so on every target.
*
* This runs from `finalize`, after `extractDefs`, which is what keeps it clear of the `$ref`
* machinery: a member extracted into `$defs` is already a `$ref` by now and declines to fold, so it
* keeps its reference and its own closedness rather than being inlined as a stale copy. */
function foldIntersection(json) {
	const allOf = json.allOf;
	if (!Array.isArray(allOf) || allOf.length < 2) return;
	for (const key of FOLDABLE_KEYS) if (key in json) return;
	const unions = allOf.filter((m) => UNION_KEYS.some((k) => Array.isArray(m[k])));
	let folded = null;
	if (!unions.length) folded = foldObjects(allOf);
	else {
		const union = unions[0];
		const keyword = UNION_KEYS.find((k) => Array.isArray(union[k]));
		if (Object.keys(union).length !== 1) return;
		const rest = allOf.filter((m) => m !== union);
		const branches = union[keyword].map((branch) => foldObjects([...rest, branch]));
		if (branches.some((b) => !b)) return;
		folded = { [keyword]: branches };
	}
	if (!folded) return;
	delete json.allOf;
	assignProps(json, folded);
}
function finalize(ctx, schema) {
	const root = ctx.seen.get(schema);
	if (!root) throw new Error("Unprocessed schema. This is a bug in Zod.");
	const flattenRef = (zodSchema) => {
		const seen = ctx.seen.get(zodSchema);
		if (seen.ref === null) return;
		const schema = seen.def ?? seen.schema;
		const _cached = { ...schema };
		const ref = seen.ref;
		seen.ref = null;
		if (ref) {
			flattenRef(ref);
			const refSeen = ctx.seen.get(ref);
			const refSchema = refSeen.schema;
			if (refSchema.$ref && (ctx.target === "draft-07" || ctx.target === "draft-04" || ctx.target === "openapi-3.0")) {
				schema.allOf = schema.allOf ?? [];
				schema.allOf.push(refSchema);
			} else assignProps(schema, refSchema);
			assignProps(schema, _cached);
			if (zodSchema._zod.parent === ref) for (const key in schema) {
				if (key === "$ref" || key === "allOf") continue;
				if (!(key in _cached)) delete schema[key];
			}
			if (refSchema.$ref && refSeen.def) for (const key in schema) {
				if (key === "$ref" || key === "allOf") continue;
				if (key in refSeen.def && JSON.stringify(schema[key]) === JSON.stringify(refSeen.def[key])) delete schema[key];
			}
		}
		const parent = zodSchema._zod.parent;
		if (parent && parent !== ref) {
			flattenRef(parent);
			const parentSeen = ctx.seen.get(parent);
			if (parentSeen?.schema.$ref) {
				schema.$ref = parentSeen.schema.$ref;
				if (parentSeen.def) for (const key in schema) {
					if (key === "$ref" || key === "allOf") continue;
					if (key in parentSeen.def && JSON.stringify(schema[key]) === JSON.stringify(parentSeen.def[key])) delete schema[key];
				}
			}
		}
		ctx.override({
			zodSchema,
			jsonSchema: schema,
			path: seen.path ?? []
		});
	};
	if (!ctx.external || ctx.sharedEmitDoneFor !== ctx.external) {
		for (const entry of [...ctx.seen.entries()].reverse()) flattenRef(entry[0]);
		if (ctx.target !== "openapi-3.0") for (const entry of ctx.seen.entries()) compactTypeUnion(entry[1].def ?? entry[1].schema);
		for (const rewrite of ctx.deferred) rewrite();
		if (ctx.intersections.length) {
			const carriers = /* @__PURE__ */ new Map();
			for (const seen of ctx.seen.values()) for (const json of [seen.schema, seen.def]) {
				const allOf = json?.allOf;
				if (!Array.isArray(allOf)) continue;
				const existing = carriers.get(allOf);
				if (existing) existing.push(json);
				else carriers.set(allOf, [json]);
			}
			for (const allOf of ctx.intersections) for (const json of carriers.get(allOf) ?? []) foldIntersection(json);
		}
	}
	const result = {};
	if (ctx.target === "draft-2020-12") result.$schema = "https://json-schema.org/draft/2020-12/schema";
	else if (ctx.target === "draft-07") result.$schema = "http://json-schema.org/draft-07/schema#";
	else if (ctx.target === "draft-04") result.$schema = "http://json-schema.org/draft-04/schema#";
	else if (ctx.target === "openapi-3.0") {}
	if (ctx.external?.uri) {
		const id = ctx.external.registry.get(schema)?.id;
		if (!id) throw new Error("Schema is missing an `id` property");
		result.$id = ctx.external.uri(id);
	}
	assignProps(result, root.defId ? root.schema : root.def ?? root.schema);
	const rootMetaId = ctx.metadataRegistry.get(schema)?.id;
	if (rootMetaId !== void 0 && result.id === rootMetaId) delete result.id;
	const defs = ctx.external?.defs ?? {};
	if (!ctx.external || ctx.sharedEmitDoneFor !== ctx.external) for (const entry of ctx.seen.entries()) {
		const seen = entry[1];
		if (seen.def && seen.defId) {
			if (seen.def.id === seen.defId) delete seen.def.id;
			assignProp(defs, seen.defId, seen.def);
		}
	}
	if (ctx.external) ctx.sharedEmitDoneFor = ctx.external;
	if (ctx.external) {} else if (Object.keys(defs).length > 0) {
		if (ctx.target === "draft-2020-12") result.$defs = defs;
		else result.definitions = defs;
	}
	try {
		const finalized = JSON.parse(JSON.stringify(result));
		Object.defineProperty(finalized, "~standard", {
			value: {
				...schema["~standard"],
				jsonSchema: {
					input: createStandardJSONSchemaMethod(schema, "input", ctx.processors),
					output: createStandardJSONSchemaMethod(schema, "output", ctx.processors)
				}
			},
			enumerable: false,
			writable: false
		});
		return finalized;
	} catch (_err) {
		throw new Error("Error converting schema to JSON.");
	}
}
function isTransforming(_schema, _ctx) {
	const ctx = _ctx ?? { seen: /* @__PURE__ */ new Set() };
	if (ctx.seen.has(_schema)) return false;
	ctx.seen.add(_schema);
	const def = _schema._zod.def;
	if (def.type === "transform") return true;
	if (def.type === "array") return isTransforming(def.element, ctx);
	if (def.type === "set") return isTransforming(def.valueType, ctx);
	if (def.type === "lazy") return isTransforming(def.getter(), ctx);
	if (def.type === "promise" || def.type === "optional" || def.type === "nonoptional" || def.type === "nullable" || def.type === "readonly" || def.type === "default" || def.type === "prefault" || def.type === "catch") return isTransforming(def.innerType, ctx);
	if (def.type === "intersection") return isTransforming(def.left, ctx) || isTransforming(def.right, ctx);
	if (def.type === "record" || def.type === "map") return isTransforming(def.keyType, ctx) || isTransforming(def.valueType, ctx);
	if (def.type === "pipe") {
		if (_schema._zod.traits.has("$ZodCodec")) return true;
		return isTransforming(def.in, ctx) || isTransforming(def.out, ctx);
	}
	if (def.type === "object") {
		for (const key in def.shape) if (isTransforming(def.shape[key], ctx)) return true;
		return false;
	}
	if (def.type === "union") {
		for (const option of def.options) if (isTransforming(option, ctx)) return true;
		return false;
	}
	if (def.type === "tuple") {
		for (const item of def.items) if (isTransforming(item, ctx)) return true;
		if (def.rest && isTransforming(def.rest, ctx)) return true;
		return false;
	}
	return false;
}
/**
* Creates a toJSONSchema method for a schema instance.
* This encapsulates the logic of initializing context, processing, extracting defs, and finalizing.
*/
const createToJSONSchemaMethod = (schema, processors = {}) => (params) => {
	const ctx = initializeContext({
		...params,
		processors
	});
	processSchema(schema, ctx);
	extractDefs(ctx, schema);
	return finalize(ctx, schema);
};
const createStandardJSONSchemaMethod = (schema, io, processors = {}) => (params) => {
	const { libraryOptions, target } = params ?? {};
	const ctx = initializeContext({
		...libraryOptions ?? {},
		target,
		io,
		processors
	});
	processSchema(schema, ctx);
	extractDefs(ctx, schema);
	return finalize(ctx, schema);
};
//#endregion
//#region ../../node_modules/.pnpm/zod@4.6.7/node_modules/zod/v4/core/json-schema-processors.js
const narrowMin = (agg, key, value) => {
	if (agg[key] === void 0 || value > agg[key]) agg[key] = value;
};
const narrowMax = (agg, key, value) => {
	if (agg[key] === void 0 || value < agg[key]) agg[key] = value;
};
const narrowBoth = (agg, value) => {
	narrowMin(agg, "minimum", value);
	narrowMax(agg, "maximum", value);
};
const addDivisor = (agg, value) => {
	agg.multipleOf ?? (agg.multipleOf = []);
	if (!agg.multipleOf.includes(value)) agg.multipleOf.push(value);
};
const addPattern = (agg, pattern) => {
	agg.patterns ?? (agg.patterns = /* @__PURE__ */ new Set());
	agg.patterns.add(pattern);
};
const intersectMime = (agg, mime) => {
	agg.mime = agg.mime ? agg.mime.filter((m) => mime.includes(m)) : [...mime];
};
const setFormat = (agg, format) => {
	agg.format = format;
	if (format.includes("int")) agg.isInt = true;
};
const minContributor = (agg, def) => narrowMin(agg, "minimum", def.minimum);
const maxContributor = (agg, def) => narrowMax(agg, "maximum", def.maximum);
const formatContributor = (ranges) => (agg, def) => {
	setFormat(agg, def.format);
	const [minimum, maximum] = ranges[def.format];
	narrowMin(agg, "minimum", minimum);
	narrowMax(agg, "maximum", maximum);
};
const contributors = {
	greater_than: (agg, def) => narrowMin(agg, def.inclusive ? "minimum" : "exclusiveMinimum", def.value),
	less_than: (agg, def) => narrowMax(agg, def.inclusive ? "maximum" : "exclusiveMaximum", def.value),
	multiple_of: (agg, def) => addDivisor(agg, def.value),
	number_format: formatContributor(NUMBER_FORMAT_RANGES),
	bigint_format: formatContributor(BIGINT_FORMAT_RANGES),
	min_length: minContributor,
	max_length: maxContributor,
	length_equals: (agg, def) => narrowBoth(agg, def.length),
	min_size: minContributor,
	max_size: maxContributor,
	size_equals: (agg, def) => narrowBoth(agg, def.size),
	string_format: (agg, def) => {
		setFormat(agg, def.format);
		if (def.pattern) addPattern(agg, def.pattern);
		if (def.format === "base64" || def.format === "base64url") agg.contentEncoding = def.format;
		if (def.local || def.precision === -1) agg.laxFormat = true;
	},
	mime_type: (agg, def) => intersectMime(agg, def.mime)
};
function aggregateChecks(schema) {
	const agg = {};
	const def = schema._zod.def;
	const list = schema._zod.traits.has("$ZodCheck") ? [schema, ...def.checks ?? []] : def.checks ?? [];
	for (const ch of list) contributors[ch._zod.def.check]?.(agg, ch._zod.def);
	const bag = schema._zod.bag;
	if (bag.minimum !== void 0) narrowMin(agg, "minimum", bag.minimum);
	if (bag.exclusiveMinimum !== void 0) narrowMin(agg, "exclusiveMinimum", bag.exclusiveMinimum);
	if (bag.maximum !== void 0) narrowMax(agg, "maximum", bag.maximum);
	if (bag.exclusiveMaximum !== void 0) narrowMax(agg, "exclusiveMaximum", bag.exclusiveMaximum);
	if (bag.multipleOf !== void 0) addDivisor(agg, bag.multipleOf);
	if (bag.format !== void 0) {
		agg.format ?? (agg.format = bag.format);
		if (bag.format.includes("int")) agg.isInt = true;
	}
	if (bag.mime) intersectMime(agg, bag.mime);
	for (const pattern of bag.patterns ?? []) addPattern(agg, pattern);
	return agg;
}
const formatMap = {
	guid: "uuid",
	url: "uri",
	datetime: "date-time",
	json_string: "json-string",
	regex: ""
};
const exactPatterns = /* @__PURE__ */ new Map([[base64Charset, base64], [base64urlCharset, base64url]]);
const exactPattern = (p) => exactPatterns.get(p) ?? p;
const stringProcessor = (schema, ctx, _json, _params) => {
	const json = _json;
	json.type = "string";
	const { minimum, maximum, format, patterns, contentEncoding, laxFormat } = aggregateChecks(schema);
	if (typeof minimum === "number") json.minLength = minimum;
	if (typeof maximum === "number") json.maxLength = maximum;
	if (format) {
		json.format = formatMap[format] ?? format;
		if (json.format === "") delete json.format;
		if (format === "time" || laxFormat) delete json.format;
	}
	if (contentEncoding) json.contentEncoding = contentEncoding;
	if (patterns && patterns.size > 0) {
		const patternList = [...patterns].map(exactPattern);
		if (patternList.length === 1) json.pattern = patternList[0].source;
		else if (patternList.length > 1) json.allOf = [...patternList.map((regex) => ({
			...ctx.target === "draft-07" || ctx.target === "draft-04" || ctx.target === "openapi-3.0" ? { type: "string" } : {},
			pattern: regex.source
		}))];
	}
};
const numberProcessor = (schema, ctx, _json, params) => {
	const json = _json;
	const { minimum, maximum, multipleOf, exclusiveMaximum, exclusiveMinimum, isInt } = aggregateChecks(schema);
	json.type = isInt ? "integer" : "number";
	const exMin = typeof exclusiveMinimum === "number" && exclusiveMinimum >= (minimum ?? Number.NEGATIVE_INFINITY);
	const exMax = typeof exclusiveMaximum === "number" && exclusiveMaximum <= (maximum ?? Number.POSITIVE_INFINITY);
	const legacy = ctx.target === "draft-04" || ctx.target === "openapi-3.0";
	if (exMin) {
		if (legacy) {
			json.minimum = exclusiveMinimum;
			json.exclusiveMinimum = true;
		} else json.exclusiveMinimum = exclusiveMinimum;
	} else if (typeof minimum === "number") json.minimum = minimum;
	if (exMax) {
		if (legacy) {
			json.maximum = exclusiveMaximum;
			json.exclusiveMaximum = true;
		} else json.exclusiveMaximum = exclusiveMaximum;
	} else if (typeof maximum === "number") json.maximum = maximum;
	if (multipleOf) {
		const divisors = /* @__PURE__ */ new Set();
		for (const divisor of multipleOf) if (Number.isFinite(divisor) && divisor !== 0) divisors.add(Math.abs(divisor));
		else handleUnrepresentable(schema, ctx, json, params, `A multipleOf divisor of ${divisor} cannot be represented in JSON Schema`);
		const [first, ...rest] = divisors;
		if (first !== void 0) json.multipleOf = first;
		if (rest.length) json.allOf = [...json.allOf ?? [], ...rest.map((m) => ({ multipleOf: m }))];
	}
};
const neverProcessor = (_schema, _ctx, json, _params) => {
	json.not = {};
};
const enumProcessor = (schema, _ctx, json, _params) => {
	const def = schema._zod.def;
	const values = getEnumValues(def.entries);
	if (values.length === 0) {
		json.not = {};
		return;
	}
	if (values.every((v) => typeof v === "number")) json.type = "number";
	if (values.every((v) => typeof v === "string")) json.type = "string";
	json.enum = values;
};
const literalProcessor = (schema, ctx, json, params) => {
	const def = schema._zod.def;
	if (def.values.length === 0) {
		json.not = {};
		return;
	}
	const vals = [];
	for (const val of def.values) if (val === void 0) {
		if (handleUnrepresentable(schema, ctx, json, params, "Literal `undefined` cannot be represented in JSON Schema")) return;
	} else if (typeof val === "bigint") {
		if (handleUnrepresentable(schema, ctx, json, params, "BigInt literals cannot be represented in JSON Schema")) return;
		vals.push(Number(val));
	} else vals.push(val);
	if (vals.length === 0) {} else if (vals.length === 1) {
		const val = vals[0];
		json.type = val === null ? "null" : typeof val;
		if (ctx.target === "draft-04" || ctx.target === "openapi-3.0") json.enum = [val];
		else json.const = val;
	} else {
		if (vals.every((v) => typeof v === "number")) json.type = "number";
		if (vals.every((v) => typeof v === "string")) json.type = "string";
		if (vals.every((v) => typeof v === "boolean")) json.type = "boolean";
		if (vals.every((v) => v === null)) json.type = "null";
		json.enum = vals;
	}
};
const customProcessor = (schema, ctx, json, params) => {
	handleUnrepresentable(schema, ctx, json, params, "Custom types cannot be represented in JSON Schema");
};
const transformProcessor = (schema, ctx, json, params) => {
	handleUnrepresentable(schema, ctx, json, params, "Transforms cannot be represented in JSON Schema");
};
const arrayProcessor = (schema, ctx, _json, params) => {
	const json = _json;
	const def = schema._zod.def;
	const { minimum, maximum } = aggregateChecks(schema);
	if (typeof minimum === "number") json.minItems = minimum;
	if (typeof maximum === "number") json.maxItems = maximum;
	json.type = "array";
	json.items = processSchema(def.element, ctx, {
		...params,
		path: [...params.path, "items"]
	});
};
function inputOptin(schema) {
	const def = schema._zod.def;
	if (def.type === "pipe" && def.in._zod.traits.has("$ZodTransform")) return inputOptin(def.out);
	if (def.type === "catch") return inputOptin(def.innerType);
	return schema._zod.optin;
}
const objectProcessor = (schema, ctx, _json, params) => {
	const json = _json;
	const def = schema._zod.def;
	const shape = def.shape;
	if (Object.getOwnPropertySymbols(shape).length && handleUnrepresentable(schema, ctx, json, params, "Symbol keys cannot be represented in JSON Schema")) return;
	json.type = "object";
	json.properties = {};
	for (const key in shape) assignProp(json.properties, key, processSchema(shape[key], ctx, {
		...params,
		path: [
			...params.path,
			"properties",
			key
		]
	}));
	const requiredKeys = [];
	for (const key of Object.keys(shape)) {
		const field = def.shape[key];
		if (ctx.io === "input" ? inputOptin(field) === void 0 : field._zod.optout === void 0) requiredKeys.push(key);
	}
	if (requiredKeys.length > 0) json.required = requiredKeys;
	if (def.catchall?._zod.def.type === "never") json.additionalProperties = false;
	else if (!def.catchall) {
		if (ctx.io === "output") json.additionalProperties = false;
	} else if (def.catchall) json.additionalProperties = processSchema(def.catchall, ctx, {
		...params,
		path: [...params.path, "additionalProperties"]
	});
};
const unionProcessor = (schema, ctx, json, params) => {
	const def = schema._zod.def;
	const isExclusive = def.inclusive === false;
	const options = def.options.map((x, i) => processSchema(x, ctx, {
		...params,
		path: [
			...params.path,
			isExclusive ? "oneOf" : "anyOf",
			i
		]
	}));
	if (isExclusive) json.oneOf = options;
	else json.anyOf = options;
};
const intersectionProcessor = (schema, ctx, json, params) => {
	const def = schema._zod.def;
	const a = processSchema(def.left, ctx, {
		...params,
		path: [
			...params.path,
			"allOf",
			0
		]
	});
	const b = processSchema(def.right, ctx, {
		...params,
		path: [
			...params.path,
			"allOf",
			1
		]
	});
	const isSimpleIntersection = (val) => "allOf" in val && Object.keys(val).length === 1;
	const allOf = [...isSimpleIntersection(a) ? a.allOf : [a], ...isSimpleIntersection(b) ? b.allOf : [b]];
	json.allOf = allOf;
	ctx.intersections.push(allOf);
};
const nullableProcessor = (schema, ctx, json, params) => {
	const def = schema._zod.def;
	const inner = processSchema(def.innerType, ctx, params);
	const seen = ctx.seen.get(schema);
	if (ctx.target === "openapi-3.0") {
		seen.ref = def.innerType;
		json.nullable = true;
	} else json.anyOf = [inner, { type: "null" }];
};
const nonoptionalProcessor = (schema, ctx, _json, params) => {
	const def = schema._zod.def;
	processSchema(def.innerType, ctx, params);
	const seen = ctx.seen.get(schema);
	seen.ref = def.innerType;
};
/** Round-trips a default value through JSON so the emitted schema is guaranteed to be valid JSON.
* A BigInt has no reliable encoding, so it goes through `unrepresentable` like any other
* unrepresentable value. Returns a sentinel when the caller must not write a default of its own. */
const UNREPRESENTABLE_DEFAULT = Symbol();
function serializeDefaultValue(value, schema, ctx, json, params) {
	let unrepresentable = false;
	const serialized = JSON.stringify(value, (_, val) => {
		if (typeof val !== "bigint") return val;
		unrepresentable = true;
		return null;
	});
	if (!unrepresentable) return JSON.parse(serialized);
	handleUnrepresentable(schema, ctx, json, params, "BigInt defaults cannot be represented in JSON Schema");
	return UNREPRESENTABLE_DEFAULT;
}
const defaultProcessor = (schema, ctx, json, params) => {
	const def = schema._zod.def;
	processSchema(def.innerType, ctx, params);
	const seen = ctx.seen.get(schema);
	seen.ref = def.innerType;
	const value = serializeDefaultValue(def.defaultValue, schema, ctx, json, params);
	if (value !== UNREPRESENTABLE_DEFAULT) json.default = value;
};
const prefaultProcessor = (schema, ctx, json, params) => {
	const def = schema._zod.def;
	processSchema(def.innerType, ctx, params);
	const seen = ctx.seen.get(schema);
	seen.ref = def.innerType;
	if (ctx.io !== "input") return;
	const value = serializeDefaultValue(def.defaultValue, schema, ctx, json, params);
	if (value !== UNREPRESENTABLE_DEFAULT) json._prefault = value;
};
const catchProcessor = (schema, ctx, json, params) => {
	const def = schema._zod.def;
	processSchema(def.innerType, ctx, params);
	const seen = ctx.seen.get(schema);
	seen.ref = def.innerType;
	let catchValue;
	try {
		catchValue = def.catchValue(void 0);
	} catch {
		handleUnrepresentable(schema, ctx, json, params, "Dynamic catch values are not supported in JSON Schema");
		return;
	}
	json.default = catchValue;
};
const pipeProcessor = (schema, ctx, _json, params) => {
	const def = schema._zod.def;
	const inIsTransform = def.in._zod.traits.has("$ZodTransform");
	const innerType = ctx.io === "input" ? inIsTransform ? def.out : def.in : def.out;
	processSchema(innerType, ctx, params);
	const seen = ctx.seen.get(schema);
	seen.ref = innerType;
};
const readonlyProcessor = (schema, ctx, json, params) => {
	const def = schema._zod.def;
	processSchema(def.innerType, ctx, params);
	const seen = ctx.seen.get(schema);
	seen.ref = def.innerType;
	json.readOnly = true;
};
const optionalProcessor = (schema, ctx, _json, params) => {
	const def = schema._zod.def;
	processSchema(def.innerType, ctx, params);
	const seen = ctx.seen.get(schema);
	seen.ref = def.innerType;
};
//#endregion
//#region ../../node_modules/.pnpm/zod@4.6.7/node_modules/zod/v4/classic/errors.js
const _installedErrorProtos = /* @__PURE__ */ new WeakSet([Object.prototype, Error.prototype]);
function _lazyMethod(proto, key, make) {
	Object.defineProperty(proto, key, {
		configurable: true,
		enumerable: false,
		get() {
			const value = make(this);
			Object.defineProperty(this, key, {
				value,
				configurable: true,
				writable: true
			});
			return value;
		},
		set(value) {
			Object.defineProperty(this, key, {
				value,
				configurable: true,
				writable: true
			});
		}
	});
}
const initializer = (inst, issues) => {
	$ZodError.init(inst, issues);
	inst.name = "ZodError";
	const proto = Object.getPrototypeOf(inst);
	if (_installedErrorProtos.has(proto)) return;
	_installedErrorProtos.add(proto);
	_lazyMethod(proto, "format", (self) => (mapper) => formatError(self, mapper));
	_lazyMethod(proto, "flatten", (self) => (mapper) => flattenError(self, mapper));
	_lazyMethod(proto, "addIssue", (self) => (issue) => {
		self.issues.push(issue);
		self.message = JSON.stringify(self.issues, jsonStringifyReplacer, 2);
	});
	_lazyMethod(proto, "addIssues", (self) => (issues) => {
		self.issues.push(...issues);
		self.message = JSON.stringify(self.issues, jsonStringifyReplacer, 2);
	});
	Object.defineProperty(proto, "isEmpty", {
		configurable: true,
		enumerable: false,
		get() {
			return this.issues.length === 0;
		}
	});
};
const ZodRealError = /*@__PURE__*/ $constructor("ZodError", initializer, void 0, { Parent: Error });
//#endregion
//#region ../../node_modules/.pnpm/zod@4.6.7/node_modules/zod/v4/classic/parse.js
const parse = /* @__PURE__ */ _parse(ZodRealError);
const parseAsync = /* @__PURE__ */ _parseAsync(ZodRealError);
const safeParse = /* @__PURE__ */ _safeParse(ZodRealError);
const safeParseAsync = /* @__PURE__ */ _safeParseAsync(ZodRealError);
const encode = /* @__PURE__ */ _encode(ZodRealError);
const decode = /* @__PURE__ */ _decode(ZodRealError);
const encodeAsync = /* @__PURE__ */ _encodeAsync(ZodRealError);
const decodeAsync = /* @__PURE__ */ _decodeAsync(ZodRealError);
const safeEncode = /* @__PURE__ */ _safeEncode(ZodRealError);
const safeDecode = /* @__PURE__ */ _safeDecode(ZodRealError);
const safeEncodeAsync = /* @__PURE__ */ _safeEncodeAsync(ZodRealError);
const safeDecodeAsync = /* @__PURE__ */ _safeDecodeAsync(ZodRealError);
//#endregion
//#region ../../node_modules/.pnpm/zod@4.6.7/node_modules/zod/v4/classic/schemas.js
function _ensureDefaultLocale() {
	if (!globalConfig.localeError) config(en_default());
}
function _ensureDefaultMemoizer() {
	if (!globalConfig.memoizer) config({ memoizer: memoizer() });
}
const ZodType = /*@__PURE__*/ $constructor("ZodType", (inst, def) => {
	_ensureDefaultLocale();
	$ZodType.init(inst, def);
	inst.def = def;
	inst.type = def.type;
	return inst;
}, {
	check(...chks) {
		const def = this.def;
		return this.clone(mergeDefs(def, { checks: [...def.checks ?? [], ...chks.map((ch) => typeof ch === "function" ? { _zod: {
			check: ch,
			def: { check: "custom" },
			onattach: []
		} } : ch)] }), { parent: true });
	},
	with(...chks) {
		return this.check(...chks);
	},
	clone(def, params) {
		return clone(this, def, params);
	},
	brand() {
		return this;
	},
	register(reg, meta) {
		reg.add(this, meta);
		return this;
	},
	refine(check, params) {
		return this.check(refine(check, params));
	},
	superRefine(refinement, params) {
		return this.check(superRefine(refinement, params));
	},
	overwrite(fn) {
		return this.check(/* @__PURE__ */ _overwrite(fn));
	},
	optional() {
		return optional(this);
	},
	exactOptional() {
		return exactOptional(this);
	},
	nullable() {
		return nullable(this);
	},
	nullish() {
		return optional(nullable(this));
	},
	nonoptional(params) {
		return nonoptional(this, params);
	},
	array() {
		return array(this);
	},
	or(arg) {
		return union([this, arg]);
	},
	and(arg) {
		return intersection(this, arg);
	},
	transform(tx) {
		return pipe(this, transform(tx));
	},
	default(d) {
		return _default(this, d);
	},
	prefault(d) {
		return prefault(this, d);
	},
	catch(params) {
		return _catch(this, params);
	},
	pipe(target) {
		return pipe(this, target);
	},
	readonly() {
		return readonly(this);
	},
	describe(description) {
		const cl = this.clone();
		globalRegistry.add(cl, { description });
		return cl;
	},
	meta(...args) {
		if (args.length === 0) return globalRegistry.get(this);
		const cl = this.clone();
		globalRegistry.add(cl, args[0]);
		return cl;
	},
	isOptional() {
		return this.safeParse(void 0).success;
	},
	isNullable() {
		return this.safeParse(null).success;
	},
	apply(fn, ...args) {
		return args.length === 0 ? fn(this) : fn(this, ...args);
	},
	get "~standard"() {
		return hide(this, "~standard", {
			...standardProps(this),
			jsonSchema: {
				input: createStandardJSONSchemaMethod(this, "input"),
				output: createStandardJSONSchemaMethod(this, "output")
			}
		});
	},
	set "~standard"(value) {
		own(this, "~standard", value);
	},
	parse: function _parse(data, params) {
		return parse(this, data, params, { callee: _parse });
	},
	parseAsync: async function _parseAsync(data, params) {
		return await parseAsync(this, data, params, { callee: _parseAsync });
	},
	safeParse(data, params) {
		return safeParse(this, data, params);
	},
	async safeParseAsync(data, params) {
		return safeParseAsync(this, data, params);
	},
	get spa() {
		return this?.safeParseAsync;
	},
	set spa(value) {
		own(this, "spa", value);
	},
	validate(data, params) {
		return validate(this, data, params);
	},
	validateAsync(data, params) {
		return validateAsync$1(this, data, params);
	},
	encode: function _encode(data, params) {
		return encode(this, data, params, { callee: _encode });
	},
	decode: function _decode(data, params) {
		return decode(this, data, params, { callee: _decode });
	},
	encodeAsync: async function _encodeAsync(data, params) {
		return await encodeAsync(this, data, params, { callee: _encodeAsync });
	},
	decodeAsync: async function _decodeAsync(data, params) {
		return await decodeAsync(this, data, params, { callee: _decodeAsync });
	},
	safeEncode(data, params) {
		return safeEncode(this, data, params);
	},
	safeDecode(data, params) {
		return safeDecode(this, data, params);
	},
	async safeEncodeAsync(data, params) {
		return safeEncodeAsync(this, data, params);
	},
	async safeDecodeAsync(data, params) {
		return safeDecodeAsync(this, data, params);
	},
	toJSONSchema(params) {
		return createToJSONSchemaMethod(this, {})(params);
	},
	get description() {
		return globalRegistry.get(this)?.description;
	},
	get _def() {
		return this._zod.def;
	}
});
/** @internal */
const _ZodString = /*@__PURE__*/ $constructor("_ZodString", (inst, def) => {
	$ZodString.init(inst, def);
	ZodType.init(inst, def);
	inst._zod.processJSONSchema = (ctx, json, params) => stringProcessor(inst, ctx, json, params);
}, /*@__PURE__*/ derived({
	format: (inst) => aggregateChecks(inst).format ?? null,
	minLength: (inst) => aggregateChecks(inst).minimum ?? null,
	maxLength: (inst) => aggregateChecks(inst).maximum ?? null
}, {
	regex(...args) {
		return this.check(/* @__PURE__ */ _regex(...args));
	},
	includes(...args) {
		return this.check(/* @__PURE__ */ _includes(...args));
	},
	startsWith(...args) {
		return this.check(/* @__PURE__ */ _startsWith(...args));
	},
	endsWith(...args) {
		return this.check(/* @__PURE__ */ _endsWith(...args));
	},
	min(...args) {
		return this.check(/* @__PURE__ */ _minLength(...args));
	},
	max(...args) {
		return this.check(/* @__PURE__ */ _maxLength(...args));
	},
	length(...args) {
		return this.check(/* @__PURE__ */ _length(...args));
	},
	nonempty(...args) {
		return this.check(/* @__PURE__ */ _minLength(1, ...args));
	},
	lowercase(params) {
		return this.check(/* @__PURE__ */ _lowercase(params));
	},
	uppercase(params) {
		return this.check(/* @__PURE__ */ _uppercase(params));
	},
	trim() {
		return this.check(/* @__PURE__ */ _trim());
	},
	normalize(...args) {
		return this.check(/* @__PURE__ */ _normalize(...args));
	},
	toLowerCase() {
		return this.check(/* @__PURE__ */ _toLowerCase());
	},
	toUpperCase() {
		return this.check(/* @__PURE__ */ _toUpperCase());
	},
	slugify() {
		return this.check(/* @__PURE__ */ _slugify());
	}
}));
const ZodString = /*@__PURE__*/ $constructor("ZodString", (inst, def) => {
	$ZodString.init(inst, def);
	_ZodString.init(inst, def);
}, {
	email(params) {
		return this.check(/* @__PURE__ */ _email(ZodEmail, params));
	},
	url(params) {
		return this.check(/* @__PURE__ */ _url(ZodURL, params));
	},
	jwt(params) {
		return this.check(/* @__PURE__ */ _jwt(ZodJWT, params));
	},
	emoji(params) {
		return this.check(/* @__PURE__ */ _emoji(ZodEmoji, params));
	},
	guid(params) {
		return this.check(/* @__PURE__ */ _guid(ZodGUID, params));
	},
	uuid(params) {
		return this.check(/* @__PURE__ */ _uuid(ZodUUID, params));
	},
	uuidv4(params) {
		return this.check(/* @__PURE__ */ _uuidv4(ZodUUID, params));
	},
	uuidv6(params) {
		return this.check(/* @__PURE__ */ _uuidv6(ZodUUID, params));
	},
	uuidv7(params) {
		return this.check(/* @__PURE__ */ _uuidv7(ZodUUID, params));
	},
	nanoid(params) {
		return this.check(/* @__PURE__ */ _nanoid(ZodNanoID, params));
	},
	cuid(params) {
		return this.check(/* @__PURE__ */ _cuid(ZodCUID, params));
	},
	cuid2(params) {
		return this.check(/* @__PURE__ */ _cuid2(ZodCUID2, params));
	},
	ulid(params) {
		return this.check(/* @__PURE__ */ _ulid(ZodULID, params));
	},
	base64(params) {
		return this.check(/* @__PURE__ */ _base64(ZodBase64, params));
	},
	base64url(params) {
		return this.check(/* @__PURE__ */ _base64url(ZodBase64URL, params));
	},
	xid(params) {
		return this.check(/* @__PURE__ */ _xid(ZodXID, params));
	},
	ksuid(params) {
		return this.check(/* @__PURE__ */ _ksuid(ZodKSUID, params));
	},
	ipv4(params) {
		return this.check(/* @__PURE__ */ _ipv4(ZodIPv4, params));
	},
	ipv6(params) {
		return this.check(/* @__PURE__ */ _ipv6(ZodIPv6, params));
	},
	cidrv4(params) {
		return this.check(/* @__PURE__ */ _cidrv4(ZodCIDRv4, params));
	},
	cidrv6(params) {
		return this.check(/* @__PURE__ */ _cidrv6(ZodCIDRv6, params));
	},
	e164(params) {
		return this.check(/* @__PURE__ */ _e164(ZodE164, params));
	},
	datetime(params) {
		return this.check(/* @__PURE__ */ _isoDateTime(ZodISODateTime, params));
	},
	date(params) {
		return this.check(/* @__PURE__ */ _isoDate(ZodISODate, params));
	},
	time(params) {
		return this.check(/* @__PURE__ */ _isoTime(ZodISOTime, params));
	},
	duration(params) {
		return this.check(/* @__PURE__ */ _isoDuration(ZodISODuration, params));
	}
});
function string(params) {
	return /* @__PURE__ */ _string(ZodString, params);
}
const ZodStringFormat = /*@__PURE__*/ $constructor("ZodStringFormat", (inst, def) => {
	$ZodStringFormat.init(inst, def);
	_ZodString.init(inst, def);
});
const ZodISODateTime = /*@__PURE__*/ $constructor("ZodISODateTime", (inst, def) => {
	$ZodISODateTime.init(inst, def);
	ZodStringFormat.init(inst, def);
});
const ZodISODate = /*@__PURE__*/ $constructor("ZodISODate", (inst, def) => {
	$ZodISODate.init(inst, def);
	ZodStringFormat.init(inst, def);
});
const ZodISOTime = /*@__PURE__*/ $constructor("ZodISOTime", (inst, def) => {
	$ZodISOTime.init(inst, def);
	ZodStringFormat.init(inst, def);
});
const ZodISODuration = /*@__PURE__*/ $constructor("ZodISODuration", (inst, def) => {
	$ZodISODuration.init(inst, def);
	ZodStringFormat.init(inst, def);
});
const ZodEmail = /*@__PURE__*/ $constructor("ZodEmail", (inst, def) => {
	$ZodEmail.init(inst, def);
	ZodStringFormat.init(inst, def);
});
const ZodGUID = /*@__PURE__*/ $constructor("ZodGUID", (inst, def) => {
	$ZodGUID.init(inst, def);
	ZodStringFormat.init(inst, def);
});
const ZodUUID = /*@__PURE__*/ $constructor("ZodUUID", (inst, def) => {
	$ZodUUID.init(inst, def);
	ZodStringFormat.init(inst, def);
});
const ZodURL = /*@__PURE__*/ $constructor("ZodURL", (inst, def) => {
	$ZodURL.init(inst, def);
	ZodStringFormat.init(inst, def);
});
function url(params) {
	return /* @__PURE__ */ _url(ZodURL, params);
}
const ZodEmoji = /*@__PURE__*/ $constructor("ZodEmoji", (inst, def) => {
	$ZodEmoji.init(inst, def);
	ZodStringFormat.init(inst, def);
});
const ZodNanoID = /*@__PURE__*/ $constructor("ZodNanoID", (inst, def) => {
	$ZodNanoID.init(inst, def);
	ZodStringFormat.init(inst, def);
});
/**
* @deprecated CUID v1 is deprecated by its authors due to information leakage
* (timestamps embedded in the id). Use {@link ZodCUID2} instead.
* See https://github.com/paralleldrive/cuid.
*/
const ZodCUID = /*@__PURE__*/ $constructor("ZodCUID", (inst, def) => {
	$ZodCUID.init(inst, def);
	ZodStringFormat.init(inst, def);
});
const ZodCUID2 = /*@__PURE__*/ $constructor("ZodCUID2", (inst, def) => {
	$ZodCUID2.init(inst, def);
	ZodStringFormat.init(inst, def);
});
const ZodULID = /*@__PURE__*/ $constructor("ZodULID", (inst, def) => {
	$ZodULID.init(inst, def);
	ZodStringFormat.init(inst, def);
});
const ZodXID = /*@__PURE__*/ $constructor("ZodXID", (inst, def) => {
	$ZodXID.init(inst, def);
	ZodStringFormat.init(inst, def);
});
const ZodKSUID = /*@__PURE__*/ $constructor("ZodKSUID", (inst, def) => {
	$ZodKSUID.init(inst, def);
	ZodStringFormat.init(inst, def);
});
const ZodIPv4 = /*@__PURE__*/ $constructor("ZodIPv4", (inst, def) => {
	$ZodIPv4.init(inst, def);
	ZodStringFormat.init(inst, def);
});
const ZodIPv6 = /*@__PURE__*/ $constructor("ZodIPv6", (inst, def) => {
	$ZodIPv6.init(inst, def);
	ZodStringFormat.init(inst, def);
});
const ZodCIDRv4 = /*@__PURE__*/ $constructor("ZodCIDRv4", (inst, def) => {
	$ZodCIDRv4.init(inst, def);
	ZodStringFormat.init(inst, def);
});
const ZodCIDRv6 = /*@__PURE__*/ $constructor("ZodCIDRv6", (inst, def) => {
	$ZodCIDRv6.init(inst, def);
	ZodStringFormat.init(inst, def);
});
const ZodBase64 = /*@__PURE__*/ $constructor("ZodBase64", (inst, def) => {
	$ZodBase64.init(inst, def);
	ZodStringFormat.init(inst, def);
});
const ZodBase64URL = /*@__PURE__*/ $constructor("ZodBase64URL", (inst, def) => {
	$ZodBase64URL.init(inst, def);
	ZodStringFormat.init(inst, def);
});
const ZodE164 = /*@__PURE__*/ $constructor("ZodE164", (inst, def) => {
	$ZodE164.init(inst, def);
	ZodStringFormat.init(inst, def);
});
const ZodJWT = /*@__PURE__*/ $constructor("ZodJWT", (inst, def) => {
	$ZodJWT.init(inst, def);
	ZodStringFormat.init(inst, def);
});
const ZodNumber = /*@__PURE__*/ $constructor("ZodNumber", (inst, def) => {
	$ZodNumber.init(inst, def);
	ZodType.init(inst, def);
	inst._zod.processJSONSchema = (ctx, json, params) => numberProcessor(inst, ctx, json, params);
	inst.isFinite = true;
}, /*@__PURE__*/ derived({
	minValue: (inst) => {
		const { minimum, exclusiveMinimum } = aggregateChecks(inst);
		return Math.max(minimum ?? Number.NEGATIVE_INFINITY, exclusiveMinimum ?? Number.NEGATIVE_INFINITY);
	},
	maxValue: (inst) => {
		const { maximum, exclusiveMaximum } = aggregateChecks(inst);
		return Math.min(maximum ?? Number.POSITIVE_INFINITY, exclusiveMaximum ?? Number.POSITIVE_INFINITY);
	},
	isInt: (inst) => {
		const { isInt, multipleOf } = aggregateChecks(inst);
		return !!isInt || !!multipleOf?.some(Number.isSafeInteger);
	},
	format: (inst) => aggregateChecks(inst).format ?? null
}, {
	gt(value, params) {
		return this.check(/* @__PURE__ */ _gt(value, params));
	},
	gte(value, params) {
		return this.check(/* @__PURE__ */ _gte(value, params));
	},
	min(value, params) {
		return this.check(/* @__PURE__ */ _gte(value, params));
	},
	lt(value, params) {
		return this.check(/* @__PURE__ */ _lt(value, params));
	},
	lte(value, params) {
		return this.check(/* @__PURE__ */ _lte(value, params));
	},
	max(value, params) {
		return this.check(/* @__PURE__ */ _lte(value, params));
	},
	int(params) {
		return this.check(int(params));
	},
	safe(params) {
		return this.check(int(params));
	},
	positive(params) {
		return this.check(/* @__PURE__ */ _gt(0, params));
	},
	nonnegative(params) {
		return this.check(/* @__PURE__ */ _gte(0, params));
	},
	negative(params) {
		return this.check(/* @__PURE__ */ _lt(0, params));
	},
	nonpositive(params) {
		return this.check(/* @__PURE__ */ _lte(0, params));
	},
	multipleOf(value, params) {
		return this.check(/* @__PURE__ */ _multipleOf(value, params));
	},
	step(value, params) {
		return this.check(/* @__PURE__ */ _multipleOf(value, params));
	},
	finite() {
		return this;
	}
}));
function number(params) {
	return /* @__PURE__ */ _number(ZodNumber, params);
}
const ZodNumberFormat = /*@__PURE__*/ $constructor("ZodNumberFormat", (inst, def) => {
	$ZodNumberFormat.init(inst, def);
	ZodNumber.init(inst, def);
});
function int(params) {
	return /* @__PURE__ */ _int(ZodNumberFormat, params);
}
const ZodUnknown = /*@__PURE__*/ $constructor("ZodUnknown", (inst, def) => {
	$ZodUnknown.init(inst, def);
	ZodType.init(inst, def);
	inst._zod.processJSONSchema = (ctx, json, params) => void 0;
});
function unknown() {
	return /* @__PURE__ */ _unknown(ZodUnknown);
}
const ZodNever = /*@__PURE__*/ $constructor("ZodNever", (inst, def) => {
	$ZodNever.init(inst, def);
	ZodType.init(inst, def);
	inst._zod.processJSONSchema = (ctx, json, params) => neverProcessor(inst, ctx, json, params);
});
function never(params) {
	return /* @__PURE__ */ _never(ZodNever, params);
}
const ZodArray = /*@__PURE__*/ $constructor("ZodArray", (inst, def) => {
	_ensureDefaultMemoizer();
	$ZodArray.init(inst, def);
	ZodType.init(inst, def);
	inst._zod.processJSONSchema = (ctx, json, params) => arrayProcessor(inst, ctx, json, params);
	inst.element = def.element;
}, {
	min(n, params) {
		return this.check(/* @__PURE__ */ _minLength(n, params));
	},
	nonempty(params) {
		return this.check(/* @__PURE__ */ _minLength(1, params));
	},
	max(n, params) {
		return this.check(/* @__PURE__ */ _maxLength(n, params));
	},
	length(n, params) {
		return this.check(/* @__PURE__ */ _length(n, params));
	},
	unwrap() {
		return this.element;
	}
});
function array(element, params) {
	return /* @__PURE__ */ _array(ZodArray, element, params);
}
const ZodObject = /*@__PURE__*/ $constructor("ZodObject", (inst, def) => {
	_ensureDefaultMemoizer();
	$ZodObjectJIT.init(inst, def);
	ZodType.init(inst, def);
	inst._zod.processJSONSchema = (ctx, json, params) => objectProcessor(inst, ctx, json, params);
	installLazyProp(inst, "shape", (self) => self._zod.def.shape, false);
}, {
	keyof() {
		return _enum(Object.keys(this._zod.def.shape));
	},
	catchall(catchall) {
		return this.clone(mergeDefs(this._zod.def, { catchall }));
	},
	passthrough() {
		return this.clone(mergeDefs(this._zod.def, { catchall: unknown() }));
	},
	loose() {
		return this.clone(mergeDefs(this._zod.def, { catchall: unknown() }));
	},
	strict() {
		return this.clone(mergeDefs(this._zod.def, { catchall: never() }));
	},
	strip() {
		return this.clone(mergeDefs(this._zod.def, { catchall: void 0 }));
	},
	extend(incoming) {
		return extend(this, incoming);
	},
	safeExtend(incoming) {
		return safeExtend(this, incoming);
	},
	merge(other) {
		return merge(this, other);
	},
	pick(mask) {
		return pick(this, mask);
	},
	omit(mask) {
		return omit(this, mask);
	},
	partial(...args) {
		return partial(ZodOptional, this, args[0]);
	},
	exactPartial(...args) {
		return partial(ZodExactOptional, this, args[0], "exactPartial");
	},
	required(...args) {
		return required(ZodNonOptional, this, args[0]);
	}
});
function object(shape, params) {
	const def = {
		type: "object",
		shape: shape ?? {},
		...normalizeParams(params)
	};
	return new ZodObject(def);
}
function strictObject(shape, params) {
	return new ZodObject({
		type: "object",
		shape,
		catchall: never(),
		...normalizeParams(params)
	});
}
const ZodUnion = /*@__PURE__*/ $constructor("ZodUnion", (inst, def) => {
	$ZodUnion.init(inst, def);
	ZodType.init(inst, def);
	inst._zod.processJSONSchema = (ctx, json, params) => unionProcessor(inst, ctx, json, params);
	inst.options = def.options;
});
function union(options, params) {
	return new ZodUnion({
		type: "union",
		options,
		...normalizeParams(params)
	});
}
const ZodDiscriminatedUnion = /*@__PURE__*/ $constructor("ZodDiscriminatedUnion", (inst, def) => {
	ZodUnion.init(inst, def);
	$ZodDiscriminatedUnion.init(inst, def);
});
function discriminatedUnion(discriminator, options, params) {
	return new ZodDiscriminatedUnion({
		type: "union",
		options,
		discriminator,
		...normalizeParams(params)
	});
}
const ZodIntersection = /*@__PURE__*/ $constructor("ZodIntersection", (inst, def) => {
	$ZodIntersection.init(inst, def);
	ZodType.init(inst, def);
	inst._zod.processJSONSchema = (ctx, json, params) => intersectionProcessor(inst, ctx, json, params);
});
function intersection(left, right) {
	return new ZodIntersection({
		type: "intersection",
		left,
		right
	});
}
const ZodEnum = /*@__PURE__*/ $constructor("ZodEnum", (inst, def) => {
	$ZodEnum.init(inst, def);
	ZodType.init(inst, def);
	inst._zod.processJSONSchema = (ctx, json, params) => enumProcessor(inst, ctx, json, params);
	inst.enum = def.entries;
	inst.options = [...inst._zod.values];
	const keys = new Set(Object.keys(def.entries));
	inst.extract = (values, params) => {
		const newEntries = {};
		for (const value of values) if (keys.has(value)) newEntries[value] = def.entries[value];
		else throw new Error(`Key ${value} not found in enum`);
		return new ZodEnum({
			...def,
			checks: [],
			...normalizeParams(params),
			entries: newEntries
		});
	};
	inst.exclude = (values, params) => {
		const newEntries = { ...def.entries };
		for (const value of values) if (keys.has(value)) delete newEntries[value];
		else throw new Error(`Key ${value} not found in enum`);
		return new ZodEnum({
			...def,
			checks: [],
			...normalizeParams(params),
			entries: newEntries
		});
	};
});
function _enum(values, params) {
	const entries = Array.isArray(values) ? Object.fromEntries(values.map((v) => [v, v])) : values;
	return new ZodEnum({
		type: "enum",
		entries,
		...normalizeParams(params)
	});
}
const ZodLiteral = /*@__PURE__*/ $constructor("ZodLiteral", (inst, def) => {
	$ZodLiteral.init(inst, def);
	ZodType.init(inst, def);
	inst._zod.processJSONSchema = (ctx, json, params) => literalProcessor(inst, ctx, json, params);
	inst.values = new Set(def.values);
	Object.defineProperty(inst, "value", { get() {
		if (def.values.length > 1) throw new Error("This schema contains multiple valid literal values. Use `.values` instead.");
		return def.values[0];
	} });
});
function literal(value, params) {
	return new ZodLiteral({
		type: "literal",
		values: Array.isArray(value) ? value : [value],
		...normalizeParams(params)
	});
}
const ZodTransform = /*@__PURE__*/ $constructor("ZodTransform", (inst, def) => {
	_ensureDefaultMemoizer();
	$ZodTransform.init(inst, def);
	ZodType.init(inst, def);
	inst._zod.processJSONSchema = (ctx, json, params) => transformProcessor(inst, ctx, json, params);
	inst._zod.parse = (payload, _ctx) => {
		if (_ctx.direction === "backward") throw new $ZodEncodeError(inst.constructor.name);
		payload.addIssue = (issue$1) => {
			if (typeof issue$1 === "string") payload.issues.push(issue(issue$1, payload.value, def));
			else {
				const _issue = issue$1;
				if (_issue.fatal) _issue.continue = false;
				_issue.code ?? (_issue.code = "custom");
				if (!("input" in _issue)) _issue.input = payload.value;
				_issue.inst ?? (_issue.inst = inst);
				payload.issues.push(issue(_issue));
			}
		};
		const output = def.transform(payload.value, payload);
		if (output instanceof Promise) return output.then((output) => {
			payload.value = output;
			return payload;
		});
		payload.value = output;
		return payload;
	};
});
function transform(fn) {
	return new ZodTransform({
		type: "transform",
		transform: fn
	});
}
const ZodOptional = /*@__PURE__*/ $constructor("ZodOptional", (inst, def) => {
	$ZodOptional.init(inst, def);
	ZodType.init(inst, def);
	inst._zod.processJSONSchema = (ctx, json, params) => optionalProcessor(inst, ctx, json, params);
	inst.unwrap = () => inst._zod.def.innerType;
});
function optional(innerType) {
	return new ZodOptional({
		type: "optional",
		innerType
	});
}
const ZodExactOptional = /*@__PURE__*/ $constructor("ZodExactOptional", (inst, def) => {
	$ZodExactOptional.init(inst, def);
	ZodType.init(inst, def);
	inst._zod.processJSONSchema = (ctx, json, params) => optionalProcessor(inst, ctx, json, params);
	inst.unwrap = () => inst._zod.def.innerType;
});
function exactOptional(innerType) {
	return new ZodExactOptional({
		type: "optional",
		innerType
	});
}
const ZodNullable = /*@__PURE__*/ $constructor("ZodNullable", (inst, def) => {
	$ZodNullable.init(inst, def);
	ZodType.init(inst, def);
	inst._zod.processJSONSchema = (ctx, json, params) => nullableProcessor(inst, ctx, json, params);
	inst.unwrap = () => inst._zod.def.innerType;
});
function nullable(innerType) {
	return new ZodNullable({
		type: "nullable",
		innerType
	});
}
const ZodDefault = /*@__PURE__*/ $constructor("ZodDefault", (inst, def) => {
	$ZodDefault.init(inst, def);
	ZodType.init(inst, def);
	inst._zod.processJSONSchema = (ctx, json, params) => defaultProcessor(inst, ctx, json, params);
	inst.unwrap = () => inst._zod.def.innerType;
	inst.removeDefault = inst.unwrap;
});
function _default(innerType, defaultValue) {
	return new ZodDefault({
		type: "default",
		innerType,
		get defaultValue() {
			return typeof defaultValue === "function" ? defaultValue() : shallowClone(defaultValue);
		}
	});
}
const ZodPrefault = /*@__PURE__*/ $constructor("ZodPrefault", (inst, def) => {
	$ZodPrefault.init(inst, def);
	ZodType.init(inst, def);
	inst._zod.processJSONSchema = (ctx, json, params) => prefaultProcessor(inst, ctx, json, params);
	inst.unwrap = () => inst._zod.def.innerType;
});
function prefault(innerType, defaultValue) {
	return new ZodPrefault({
		type: "prefault",
		innerType,
		get defaultValue() {
			return typeof defaultValue === "function" ? defaultValue() : shallowClone(defaultValue);
		}
	});
}
const ZodNonOptional = /*@__PURE__*/ $constructor("ZodNonOptional", (inst, def) => {
	$ZodNonOptional.init(inst, def);
	ZodType.init(inst, def);
	inst._zod.processJSONSchema = (ctx, json, params) => nonoptionalProcessor(inst, ctx, json, params);
	inst.unwrap = () => inst._zod.def.innerType;
});
function nonoptional(innerType, params) {
	return new ZodNonOptional({
		type: "nonoptional",
		innerType,
		...normalizeParams(params)
	});
}
const ZodCatch = /*@__PURE__*/ $constructor("ZodCatch", (inst, def) => {
	$ZodCatch.init(inst, def);
	ZodType.init(inst, def);
	inst._zod.processJSONSchema = (ctx, json, params) => catchProcessor(inst, ctx, json, params);
	inst.unwrap = () => inst._zod.def.innerType;
	inst.removeCatch = inst.unwrap;
});
function _catch(innerType, catchValue) {
	return new ZodCatch({
		type: "catch",
		innerType,
		catchValue: typeof catchValue === "function" ? catchValue : constantCatch(catchValue)
	});
}
const ZodPipe = /*@__PURE__*/ $constructor("ZodPipe", (inst, def) => {
	$ZodPipe.init(inst, def);
	ZodType.init(inst, def);
	inst._zod.processJSONSchema = (ctx, json, params) => pipeProcessor(inst, ctx, json, params);
	inst.in = def.in;
	inst.out = def.out;
});
function pipe(in_, out) {
	return new ZodPipe({
		type: "pipe",
		in: in_,
		out
	});
}
const ZodReadonly = /*@__PURE__*/ $constructor("ZodReadonly", (inst, def) => {
	$ZodReadonly.init(inst, def);
	ZodType.init(inst, def);
	inst._zod.processJSONSchema = (ctx, json, params) => readonlyProcessor(inst, ctx, json, params);
	inst.unwrap = () => inst._zod.def.innerType;
});
function readonly(innerType) {
	return new ZodReadonly({
		type: "readonly",
		innerType
	});
}
const ZodCustom = /*@__PURE__*/ $constructor("ZodCustom", (inst, def) => {
	$ZodCustom.init(inst, def);
	ZodType.init(inst, def);
	inst._zod.processJSONSchema = (ctx, json, params) => customProcessor(inst, ctx, json, params);
});
function custom(fn, _params) {
	return /* @__PURE__ */ _custom(ZodCustom, fn ?? (() => true), _params);
}
function refine(fn, _params = {}) {
	return /* @__PURE__ */ _refine(ZodCustom, fn, _params);
}
function superRefine(fn, params) {
	return /* @__PURE__ */ _superRefine(fn, params);
}
//#endregion
//#region ../protocol/src/primitives.ts
const scalarStringSchema = string().refine((value) => value.isWellFormed(), "Unicode scalar string required");
const idSchema = scalarStringSchema.min(1).refine((value) => new TextEncoder().encode(value).byteLength <= 128, "ID exceeds 128 bytes");
const nonemptyStringSchema = scalarStringSchema.min(1);
const counterSchema = number().int().min(0).max(Number.MAX_SAFE_INTEGER);
const positiveCounterSchema = counterSchema.min(1);
const scopeSchema = object({
	kind: _enum(["session", "project"]),
	id: idSchema
});
const sourceRefSchema = object({
	label: scalarStringSchema,
	uri: scalarStringSchema
});
const tokenizerSchema = object({
	id: nonemptyStringSchema,
	revision: nonemptyStringSchema
});
const profileSchema = _enum([
	"events-v1",
	"changes-v1",
	"auth-v1"
]);
const boundarySchema = literal("model.before_request");
const eventTypeSchema = _enum([
	"session.started",
	"message.received",
	"tool.started",
	"tool.completed",
	"context.compacted",
	"session.ended"
]);
const inputFieldSchema = _enum([
	"current_task",
	"message_text",
	"tool_name",
	"tool_arguments",
	"tool_result",
	"tool_call_ids",
	"compaction_summary"
]);
function isJson(value, ancestors = /* @__PURE__ */ new Set()) {
	if (value === null || typeof value === "boolean") return true;
	if (typeof value === "string") return value.isWellFormed();
	if (typeof value === "number") return Number.isFinite(value);
	if (typeof value !== "object" || ancestors.has(value)) return false;
	if (!Array.isArray(value) && Object.getPrototypeOf(value) !== Object.prototype && Object.getPrototypeOf(value) !== null) return false;
	ancestors.add(value);
	const valid = Object.entries(value).every(([k, v]) => k.isWellFormed() && isJson(v, ancestors));
	ancestors.delete(value);
	return valid;
}
const jsonValueSchema = custom((value) => isJson(value), "Invalid JSON value");
const inputSchema = object({
	current_task: scalarStringSchema.optional(),
	message_text: scalarStringSchema.optional(),
	tool_name: scalarStringSchema.optional(),
	tool_arguments: jsonValueSchema.optional(),
	tool_result: jsonValueSchema.optional(),
	tool_call_ids: array(idSchema).optional(),
	compaction_summary: scalarStringSchema.optional()
});
const truncationSchema = object({
	field: inputFieldSchema,
	reason: _enum(["byte_limit", "policy"])
});
function incrementCounter(value) {
	return positiveCounterSchema.parse(counterSchema.parse(value) + 1);
}
//#endregion
//#region ../protocol/src/initialize.ts
const serverIdentitySchema = object({
	id: idSchema,
	name: scalarStringSchema
});
const limitsSchema = object({
	max_frame_bytes: positiveCounterSchema,
	max_inflight_resolves: positiveCounterSchema
});
const grantsSchema = strictObject({
	events: array(eventTypeSchema),
	input_fields: array(inputFieldSchema),
	scopes: array(strictObject(scopeSchema.shape))
});
const capabilitiesSchema = object({
	boundaries: array(boundarySchema),
	profiles: array(profileSchema),
	residency: _enum([
		"removable",
		"append_only",
		"unknown"
	])
});
const authTokenSchema = strictObject({
	token_type: literal("Bearer"),
	access_token: nonemptyStringSchema
});
const initializeParamsSchema = object({
	versions: array(nonemptyStringSchema).min(1),
	installation_id: idSchema,
	connection_id: idSchema,
	host: object({
		name: scalarStringSchema,
		version: scalarStringSchema
	}),
	capabilities: capabilitiesSchema,
	grants: grantsSchema,
	limits: limitsSchema,
	auth: authTokenSchema.optional()
}).refine((params) => params.auth === void 0 || params.capabilities.profiles.includes("auth-v1"), {
	message: "auth requires the auth-v1 profile",
	path: ["auth"]
});
const initializeResultSchema = object({
	version: nonemptyStringSchema,
	server: serverIdentitySchema,
	profiles: array(profileSchema),
	limits: limitsSchema
});
//#endregion
//#region ../protocol/src/rpc-envelope.ts
const authorizationServerSchema = url().refine((value) => {
	const url = new URL(value);
	return url.protocol === "https:" || url.protocol === "http:" && [
		"localhost",
		"127.0.0.1",
		"[::1]"
	].includes(url.hostname);
}, "authorization_server must be https, or http on a loopback host");
const authGrantTypeSchema = _enum([
	"authorization_code",
	"urn:ietf:params:oauth:grant-type:device_code",
	"client_credentials"
]);
const authRequiredDataSchema = discriminatedUnion("kind", [strictObject({
	reason: literal("auth_required"),
	kind: literal("oauth2"),
	resource: nonemptyStringSchema,
	authorization_server: authorizationServerSchema,
	grant_types: array(authGrantTypeSchema).min(1),
	scopes: array(nonemptyStringSchema)
}), strictObject({
	reason: literal("auth_required"),
	kind: literal("api_key"),
	resource: nonemptyStringSchema,
	scopes: array(nonemptyStringSchema)
})]);
const rpcErrorSchema = strictObject({
	code: number().int().min(Number.MIN_SAFE_INTEGER).max(Number.MAX_SAFE_INTEGER),
	message: scalarStringSchema,
	data: union([strictObject({ reason: scalarStringSchema }), authRequiredDataSchema]).optional()
});
const envelopeSchema = union([
	strictObject({
		jsonrpc: literal("2.0"),
		id: idSchema,
		method: scalarStringSchema,
		params: jsonValueSchema.optional()
	}),
	strictObject({
		jsonrpc: literal("2.0"),
		method: scalarStringSchema,
		params: jsonValueSchema.optional()
	}),
	strictObject({
		jsonrpc: literal("2.0"),
		id: idSchema,
		result: jsonValueSchema
	}),
	strictObject({
		jsonrpc: literal("2.0"),
		id: idSchema.nullable(),
		error: rpcErrorSchema
	})
]);
//#endregion
//#region ../protocol/src/manifest.ts
const authMetadataSchema = discriminatedUnion("kind", [strictObject({
	kind: literal("oauth2"),
	resource: nonemptyStringSchema,
	authorization_server: authorizationServerSchema,
	scopes: array(nonemptyStringSchema),
	grant_types: array(authGrantTypeSchema).min(1).optional()
}), strictObject({
	kind: literal("api_key"),
	resource: nonemptyStringSchema,
	scopes: array(nonemptyStringSchema)
})]);
const manifestSchema = object({
	manifest_version: literal("0.1"),
	server: serverIdentitySchema,
	transport: object({
		type: literal("stdio"),
		command: nonemptyStringSchema,
		args: array(scalarStringSchema)
	}),
	requires: object({
		boundaries: array(boundarySchema),
		profiles: array(profileSchema)
	}),
	requests: object({
		...grantsSchema.shape,
		scopes: array(scopeSchema),
		profiles: array(profileSchema),
		auth: authMetadataSchema.optional()
	})
}).refine((manifest) => manifest.requests.auth === void 0 || manifest.requests.profiles.includes("auth-v1"), {
	message: "auth metadata requires the auth-v1 profile",
	path: ["requests", "auth"]
});
//#endregion
//#region ../protocol/src/resolve.ts
const budgetSchema = object({
	max_tokens: counterSchema,
	max_items: counterSchema,
	max_bytes: counterSchema,
	tokenizer: tokenizerSchema
});
const itemSchema = object({
	id: idSchema,
	content: scalarStringSchema,
	scope: scopeSchema,
	relevance: number().min(0).max(1).optional(),
	source_refs: array(sourceRefSchema).optional()
});
const resolveParamsSchema = object({
	connection_id: idSchema,
	session_id: idSchema,
	model_request_id: idSchema,
	boundary: boundarySchema,
	generation: counterSchema,
	scope: scopeSchema,
	cause_event_ids: array(idSchema),
	input: inputSchema,
	truncations: array(truncationSchema),
	budget: budgetSchema,
	timeout_ms: positiveCounterSchema
});
const resolveResultSchema = object({ items: array(itemSchema) });
//#endregion
//#region ../protocol/src/event.ts
const data = inputSchema.extend({ outcome: never().optional() });
const base = {
	event_id: idSchema,
	session_id: idSchema,
	sequence: positiveCounterSchema,
	truncations: array(truncationSchema)
};
const eventParamsSchema = object({
	connection_id: idSchema,
	event: union([
		object({
			...base,
			type: eventTypeSchema.exclude(["tool.started", "tool.completed"]),
			tool_call_id: never().optional(),
			data
		}),
		object({
			...base,
			type: literal("tool.started"),
			tool_call_id: idSchema,
			data
		}),
		object({
			...base,
			type: literal("tool.completed"),
			tool_call_id: idSchema,
			data: object({
				...inputSchema.shape,
				outcome: _enum([
					"success",
					"failure",
					"cancelled"
				])
			})
		})
	])
});
//#endregion
//#region ../protocol/src/change.ts
const changeParamsSchema = object({
	connection_id: idSchema,
	change_id: idSchema,
	session_id: idSchema,
	invalidated: array(idSchema)
});
//#endregion
//#region ../protocol/src/receipt.ts
const reasons = {
	omitted: [
		"budget",
		"redundancy",
		"aborted"
	],
	rejected: ["invalid", "scope"]
};
const itemReceiptSchema = object({
	id: idSchema.optional(),
	response_index: counterSchema.optional(),
	status: _enum([
		"included",
		"omitted",
		"rejected",
		"unknown"
	]),
	reason: _enum([...reasons.omitted, ...reasons.rejected]).optional()
}).refine((v) => v.id !== void 0 || v.response_index !== void 0, "Item identity required").refine((v) => v.status === "omitted" || v.status === "rejected" ? reasons[v.status].some((r) => r === v.reason) : v.reason === void 0, "Receipt reason contradicts status");
const accountingSchema = object({
	tokenizer: tokenizerSchema,
	renderer_revision: nonemptyStringSchema,
	provider_block_tokens: counterSchema,
	context_container_tokens: counterSchema,
	full_input_tokens: counterSchema
});
const receiptParamsSchema = object({
	receipt_id: idSchema,
	connection_id: idSchema,
	session_id: idSchema,
	model_request_id: idSchema,
	resolve_request_id: idSchema,
	outcome: _enum([
		"dispatched",
		"aborted",
		"unknown",
		"no_context"
	]),
	items: array(itemReceiptSchema),
	accounting: accountingSchema.optional()
}).refine((v) => v.items.every((i) => (i.status !== "included" || v.outcome === "dispatched") && (i.status !== "unknown" || v.outcome === "unknown")), "Receipt outcome contradicts item submission");
//#endregion
//#region ../protocol/src/decode-frame.ts
var ProtocolError = class extends Error {
	code;
	constructor(code) {
		super(code);
		this.name = "ProtocolError";
		this.code = code;
	}
};
function decodeFrame(bytes, options = {}) {
	const maxBytes = options.maxFrameBytes ?? 65536;
	const maxDepth = options.maxDepth ?? 64;
	if (!Number.isSafeInteger(maxBytes) || maxBytes < 1 || !Number.isSafeInteger(maxDepth) || maxDepth < 1 || maxDepth > 256) throw new ProtocolError("invalid_limits");
	if (bytes.byteLength > maxBytes) throw new ProtocolError("frame_too_large");
	let source;
	try {
		source = new TextDecoder("utf-8", {
			fatal: true,
			ignoreBOM: true
		}).decode(bytes);
	} catch {
		throw new ProtocolError("invalid_utf8");
	}
	let position = 0;
	let itemsArrayBytes;
	const whitespace = () => {
		while ([
			32,
			9,
			10,
			13
		].includes(source.charCodeAt(position))) position++;
	};
	function string() {
		const start = position++;
		while (position < source.length) {
			const code = source.charCodeAt(position++);
			if (code === 92) {
				position++;
				continue;
			}
			if (code === 34) {
				const value = JSON.parse(source.slice(start, position));
				if (typeof value !== "string" || !value.isWellFormed()) throw new ProtocolError("invalid_unicode");
				return value;
			}
		}
		throw new ProtocolError("invalid_json");
	}
	function value(depth, path) {
		if (depth > maxDepth) throw new ProtocolError("max_depth");
		whitespace();
		const start = position;
		const character = source[position];
		if (character === "{") {
			position++;
			whitespace();
			const keys = /* @__PURE__ */ new Set();
			if (source[position] === "}") {
				position++;
				return;
			}
			for (;;) {
				if (source.charCodeAt(position) !== 34) throw new ProtocolError("invalid_json");
				const key = string();
				if (keys.has(key)) throw new ProtocolError("duplicate_key");
				keys.add(key);
				whitespace();
				if (source[position++] !== ":") throw new ProtocolError("invalid_json");
				value(depth + 1, [...path, key]);
				whitespace();
				const next = source[position++];
				if (next === "}") return;
				if (next !== ",") throw new ProtocolError("invalid_json");
				whitespace();
			}
		}
		if (character === "[") {
			position++;
			whitespace();
			if (source[position] !== "]") for (;;) {
				value(depth + 1, [...path, "[]"]);
				whitespace();
				if (source[position] === "]") break;
				if (source[position++] !== ",") throw new ProtocolError("invalid_json");
			}
			position++;
			if (path.length === 2 && path[0] === "result" && path[1] === "items") itemsArrayBytes = new TextEncoder().encode(source.slice(start, position)).byteLength;
			return;
		}
		if (source.charCodeAt(position) === 34) {
			string();
			return;
		}
		while (position < source.length && ![
			" ",
			String.fromCharCode(9),
			String.fromCharCode(10),
			String.fromCharCode(13),
			",",
			"]",
			"}"
		].includes(source[position] ?? "")) position++;
		if (position === start) throw new ProtocolError("invalid_json");
		const primitive = JSON.parse(source.slice(start, position));
		if (typeof primitive === "number" && !Number.isFinite(primitive)) throw new ProtocolError("nonfinite_number");
	}
	try {
		value(0, []);
		whitespace();
		if (position !== source.length) throw new ProtocolError("invalid_json");
		const raw = JSON.parse(source);
		const parsed = envelopeSchema.safeParse(raw);
		if (!parsed.success) throw new ProtocolError("invalid_envelope");
		return {
			message: parsed.data,
			frameBytes: bytes.byteLength,
			...itemsArrayBytes === void 0 ? {} : { itemsArrayBytes }
		};
	} catch (error) {
		if (error instanceof ProtocolError) throw error;
		throw new ProtocolError("invalid_json");
	}
}
//#endregion
//#region ../protocol/src/encode-frame.ts
function encodeFrame(message, options = {}) {
	const text = JSON.stringify(envelopeSchema.parse(message));
	const bytes = new TextEncoder().encode(text);
	decodeFrame(bytes, options);
	const frame = new Uint8Array(bytes.byteLength + 1);
	frame.set(bytes);
	frame[bytes.byteLength] = 10;
	return frame;
}
//#endregion
//#region ../protocol/src/validate-message.ts
const methodParamsSchemas = {
	initialize: initializeParamsSchema,
	"context/resolve": resolveParamsSchema,
	"events/notify": eventParamsSchema,
	"context/changed": changeParamsSchema,
	"context/receipt": receiptParamsSchema
};
const knownMessageSchema = union([
	strictObject({
		method: literal("initialize"),
		params: initializeParamsSchema
	}),
	strictObject({
		method: literal("context/resolve"),
		params: resolveParamsSchema
	}),
	strictObject({
		method: literal("events/notify"),
		params: eventParamsSchema
	}),
	strictObject({
		method: literal("context/changed"),
		params: changeParamsSchema
	}),
	strictObject({
		method: literal("context/receipt"),
		params: receiptParamsSchema
	})
]);
function validateMessage(raw) {
	const envelope = envelopeSchema.safeParse(raw);
	if (!envelope.success) return {
		kind: "close",
		reason: "invalid_envelope"
	};
	const message = envelope.data;
	if (!("method" in message)) return {
		kind: "response",
		message
	};
	const isRequest = "id" in message;
	if (!Object.hasOwn(methodParamsSchemas, message.method)) return isRequest ? {
		kind: "reject",
		id: message.id,
		code: -32601
	} : { kind: "ignore" };
	const wantsRequest = message.method === "initialize" || message.method === "context/resolve";
	const parsed = knownMessageSchema.safeParse({
		method: message.method,
		params: message.params
	});
	if (!parsed.success || isRequest !== wantsRequest) {
		if (isRequest) return {
			kind: "reject",
			id: message.id,
			code: -32602
		};
		return message.method === "context/changed" ? {
			kind: "close",
			reason: "invalid_change"
		} : {
			kind: "ignore",
			diagnostic: "invalid_notification"
		};
	}
	return {
		kind: "valid",
		message: parsed.data,
		...isRequest ? { id: message.id } : {}
	};
}
//#endregion
//#region ../protocol/src/application.ts
const names = {
	manifest_version: "manifestVersion",
	input_fields: "inputFields",
	installation_id: "installationId",
	connection_id: "connectionId",
	max_frame_bytes: "maxFrameBytes",
	max_inflight_resolves: "maxInflightResolves",
	session_id: "sessionId",
	model_request_id: "modelRequestId",
	cause_event_ids: "causeEventIds",
	timeout_ms: "timeoutMs",
	max_tokens: "maxTokens",
	max_items: "maxItems",
	max_bytes: "maxBytes",
	source_refs: "sourceRefs",
	current_task: "currentTask",
	message_text: "messageText",
	tool_name: "toolName",
	tool_arguments: "toolArguments",
	tool_result: "toolResult",
	tool_call_ids: "toolCallIds",
	compaction_summary: "compactionSummary",
	event_id: "eventId",
	tool_call_id: "toolCallId",
	change_id: "changeId",
	receipt_id: "receiptId",
	resolve_request_id: "resolveRequestId",
	response_index: "responseIndex",
	renderer_revision: "rendererRevision",
	provider_block_tokens: "providerBlockTokens",
	context_container_tokens: "contextContainerTokens",
	full_input_tokens: "fullInputTokens",
	token_type: "tokenType",
	access_token: "accessToken",
	authorization_server: "authorizationServer"
};
const reverse = Object.fromEntries(Object.entries(names).map(([a, b]) => [b, a]));
function project(value, keys) {
	if (Array.isArray(value)) return value.map((v) => project(v, keys));
	if (value === null || typeof value !== "object") return value;
	for (const key of Object.keys(value)) if (keys === reverse && Object.hasOwn(names, key)) throw new TypeError("wire_key_in_application");
	return Object.fromEntries(Object.entries(value).map(([key, v]) => [Object.hasOwn(keys, key) ? keys[key] : key, [
		"tool_arguments",
		"tool_result",
		"toolArguments",
		"toolResult"
	].includes(key) ? v : project(v, keys)]));
}
function mapping(schema) {
	function isApplication(value) {
		return schema.safeParse(project(value, reverse)).success;
	}
	return {
		fromWire(value) {
			const mapped = project(schema.parse(value), names);
			if (!isApplication(mapped)) throw new TypeError("invalid_application_projection");
			return mapped;
		},
		toWire(value) {
			return schema.parse(project(value, reverse));
		}
	};
}
const inputMapping = mapping(inputSchema);
const itemMapping = mapping(itemSchema);
const resolveMapping = mapping(resolveParamsSchema);
const resolveResultMapping = mapping(resolveResultSchema);
const initializeMapping = mapping(initializeParamsSchema);
const initializeResultMapping = mapping(initializeResultSchema);
const grantsMapping = mapping(grantsSchema);
const eventMapping = mapping(eventParamsSchema);
const changeMapping = mapping(changeParamsSchema);
const receiptMapping = mapping(receiptParamsSchema);
const manifestMapping = mapping(manifestSchema);
//#endregion
//#region ../protocol/src/connection-policy.ts
function sameScope(a, b) {
	return a.kind === b.kind && a.id === b.id;
}
function resolveAuthorized(request, connection) {
	return request.connection_id === connection.connectionId && connection.boundaries.includes(request.boundary) && connection.grants.scopes.some((s) => sameScope(s, request.scope)) && (request.scope.kind !== "session" || request.scope.id === request.session_id) && Object.keys(request.input).every((k) => connection.grants.inputFields.some((f) => f === k)) && request.truncations.every((t) => connection.grants.inputFields.includes(t.field));
}
function eventAuthorized(event, connection, binding) {
	return connection.profiles.includes("events-v1") && connection.grants.events.includes(event.type) && connection.grants.scopes.some((s) => s.kind === "session" ? s.id === event.session_id : binding !== void 0 && sameScope(s, binding)) && Object.keys(event.data).every((k) => k === "outcome" && event.type === "tool.completed" || connection.grants.inputFields.some((f) => f === k)) && event.truncations.every((t) => connection.grants.inputFields.includes(t.field));
}
function itemScopeAuthorized(scope, request) {
	return sameScope(scope, request.scope) || scope.kind === "session" && scope.id === request.sessionId;
}
function canonicalValue(value) {
	if (Array.isArray(value)) return "[" + value.map(canonicalValue).join(",") + "]";
	if (value !== null && typeof value === "object") return "{" + Object.entries(value).sort(([a], [b]) => a < b ? -1 : a > b ? 1 : 0).map(([k, v]) => JSON.stringify(k) + ":" + canonicalValue(v)).join(",") + "}";
	return JSON.stringify(value) ?? "null";
}
//#endregion
//#region ../host/src/provider-lifecycle.ts
function providerDown(p) {
	return p.revoked || p.authRequired || p.client.state !== "ready";
}
function noteAuthFailure(p, result) {
	if (result.kind === "resolved" || p.authRequired || !(result.failure.kind === "auth_required" || result.failure.kind === "protocol" && result.failure.code === -32007)) return;
	p.authRequired = true;
	p.epoch = incrementCounter(p.epoch);
}
function fenceProvider(p) {
	p.epoch = incrementCounter(p.epoch);
	for (const c of p.controllers) c.abort();
}
function subscribe(p, sessionIds, sessions) {
	const offChange = p.client.onChanged((change) => {
		if (sessionIds.has(change.sessionId) && (sessions.get(change.sessionId)?.ended() ?? true)) return;
		const generation = p.generations.get(change.sessionId);
		if (generation === void 0) {
			p.client.close();
			return;
		}
		try {
			p.generations.set(change.sessionId, incrementCounter(generation));
		} catch {
			fenceProvider(p);
			p.client.close();
		}
	});
	const offClose = p.client.onClosed(() => fenceProvider(p));
	p.unsubscribe = () => {
		offChange();
		offClose();
	};
}
function isAbandoned(result) {
	return result.kind === "failed" && result.origin === "local" && [
		"timeout",
		"cancelled",
		"stale",
		"transport"
	].includes(result.failure.kind);
}
//#endregion
//#region ../client/src/client-contract.ts
var ConfigurationError = class extends Error {
	code;
	constructor(code) {
		super(code);
		this.name = "ConfigurationError";
		this.code = code;
	}
};
var ConnectionError = class extends Error {
	code;
	auth;
	constructor(code, auth) {
		super(code);
		this.name = "ConnectionError";
		this.code = code;
		this.auth = auth;
	}
};
function configuration(operation) {
	try {
		return operation();
	} catch {
		throw new ConfigurationError("invalid_configuration");
	}
}
function duration(value) {
	if (!Number.isSafeInteger(value) || value < 1 || value > 2147483647) throw new ConfigurationError("invalid_duration");
	return value;
}
function capacity(value) {
	return duration(value);
}
function validateRequirements(manifest, boundaries, profiles) {
	return manifest.requires.boundaries.every((b) => boundaries.includes(b)) && manifest.requires.profiles.every((p) => profiles.includes(p));
}
//#endregion
//#region ../client/src/auth-requirement.ts
function authRequirementOf(data) {
	const parsed = authRequiredDataSchema.safeParse(data);
	if (!parsed.success) return;
	const value = parsed.data;
	if (value.kind === "api_key") return {
		kind: "api_key",
		resource: value.resource,
		scopes: value.scopes
	};
	return {
		kind: "oauth2",
		resource: value.resource,
		authorizationServer: value.authorization_server,
		grantTypes: value.grant_types,
		scopes: value.scopes
	};
}
//#endregion
//#region ../client/src/negotiate.ts
function prepareOffer(manifest, offer) {
	configuration(() => manifestMapping.toWire(manifest));
	const params = configuration(() => initializeMapping.fromWire(initializeMapping.toWire({
		...offer,
		connectionId: randomUUID()
	})));
	if (!validateRequirements(manifest, params.capabilities.boundaries, params.capabilities.profiles)) throw new ConfigurationError("unsupported_requirements");
	return params;
}
function negotiate(manifest, transport, params, options) {
	const timeout = duration(options.initializeTimeoutMs ?? 5e3);
	return new Promise((resolve, reject) => {
		let done = false;
		let offFrame = () => {};
		let offClose = () => {};
		const timer = setTimeout(() => fail("initialize_timeout"), timeout);
		const abort = () => fail("cancelled");
		function clean() {
			clearTimeout(timer);
			offFrame();
			offClose();
			options.signal?.removeEventListener("abort", abort);
		}
		function fail(code, auth) {
			if (done) return;
			done = true;
			clean();
			transport.close();
			reject(new ConnectionError(code, auth));
		}
		const id = randomUUID();
		const buffered = [];
		let initialized = false;
		function frame(frame) {
			if (initialized) {
				if (buffered.length >= 32) {
					transport.close("protocol_error");
					return;
				}
				buffered.push(frame);
				return;
			}
			const message = frame.message;
			if ("id" in message && message.id === id && "error" in message && message.error.code === -32007) {
				const auth = authRequirementOf(message.error.data);
				if (auth) {
					fail("auth_required", auth);
					return;
				}
			}
			if (!("id" in message) || message.id !== id || !("result" in message)) {
				fail("invalid_initialize");
				return;
			}
			try {
				const result = initializeResultMapping.fromWire(message.result);
				if (!params.versions.includes(result.version) || result.server.id !== manifest.server.id || !validateRequirements(manifest, params.capabilities.boundaries, result.profiles) || !result.profiles.every((x) => params.capabilities.profiles.includes(x))) {
					fail("invalid_negotiation");
					return;
				}
				const connection = {
					connectionId: params.connectionId,
					installationId: params.installationId,
					version: result.version,
					server: result.server,
					profiles: result.profiles,
					boundaries: params.capabilities.boundaries,
					grants: params.grants,
					limits: {
						maxFrameBytes: Math.min(params.limits.maxFrameBytes, result.limits.maxFrameBytes),
						maxInflightResolves: Math.min(params.limits.maxInflightResolves, result.limits.maxInflightResolves)
					},
					residency: params.capabilities.residency
				};
				transport.setLimits(connection.limits);
				done = true;
				initialized = true;
				clearTimeout(timer);
				offClose();
				options.signal?.removeEventListener("abort", abort);
				resolve({
					connection,
					buffered,
					release: offFrame
				});
			} catch {
				fail("invalid_negotiation");
			}
		}
		offClose = transport.onClosed(() => fail("transport_closed"));
		if (done) {
			offClose();
			return;
		}
		offFrame = transport.onFrame(frame);
		options.signal?.addEventListener("abort", abort, { once: true });
		if (options.signal?.aborted) {
			fail("cancelled");
			return;
		}
		try {
			if (transport.send({
				jsonrpc: "2.0",
				id,
				method: "initialize",
				params: initializeMapping.toWire(params)
			}).kind !== "queued") fail("transport_closed");
		} catch {
			fail("invalid_initialize");
		}
	});
}
//#endregion
//#region ../client/src/rejected-items.ts
function rejectedItems(value, request) {
	if (value === null || typeof value !== "object" || !("items" in value) || !Array.isArray(value.items)) return [];
	return value.items.map((item, responseIndex) => {
		const id = idSchema.safeParse(item !== null && typeof item === "object" && "id" in item ? item.id : void 0);
		const parsed = itemSchema.safeParse(item);
		return {
			...id.success ? { id: id.data } : {},
			responseIndex,
			status: "rejected",
			reason: parsed.success && !itemScopeAuthorized(itemMapping.fromWire(parsed.data).scope, request) ? "scope" : "invalid"
		};
	});
}
//#endregion
//#region ../client/src/pending-resolves.ts
var PendingResolves = class {
	waiting = [];
	live = /* @__PURE__ */ new Map();
	draining = /* @__PURE__ */ new Map();
	models = /* @__PURE__ */ new Set();
	stopped = false;
	dispatching = false;
	connection;
	transport;
	maxPending;
	constructor(connection, transport, maxPending) {
		this.connection = connection;
		this.transport = transport;
		this.maxPending = maxPending;
	}
	resolve(input, options) {
		const queueTimeout = duration(options.queueTimeoutMs ?? 5e3);
		duration(input.timeoutMs);
		if (this.stopped) return Promise.resolve({
			kind: "not_issued",
			failure: {
				kind: "transport",
				reason: "closed"
			}
		});
		if (this.models.has(input.modelRequestId) || this.waiting.length >= this.maxPending) return Promise.resolve({
			kind: "not_issued",
			failure: {
				kind: "resource_exhausted",
				reason: "pending_limit"
			}
		});
		if (options.signal?.aborted) return Promise.resolve({
			kind: "not_issued",
			failure: { kind: "cancelled" }
		});
		return new Promise((resolve) => {
			const pending = {
				id: randomUUID(),
				input,
				finish: resolve,
				signal: options.signal,
				abort: () => this.fail(pending, { kind: "cancelled" }),
				timer: setTimeout(() => this.fail(pending, { kind: "timeout" }), queueTimeout),
				issued: false,
				sending: false,
				deferred: void 0,
				response: void 0,
				settled: false,
				deadline: Infinity
			};
			this.models.add(input.modelRequestId);
			this.waiting.push(pending);
			options.signal?.addEventListener("abort", pending.abort, { once: true });
			this.pump();
		});
	}
	settle(pending, result) {
		if (pending.settled) return;
		pending.settled = true;
		clearTimeout(pending.timer);
		pending.signal?.removeEventListener("abort", pending.abort);
		if (this.live.delete(pending.id) && pending.issued && !this.stopped) this.draining.set(pending.id, setTimeout(() => this.drained(pending.id), pending.input.timeoutMs));
		const index = this.waiting.indexOf(pending);
		if (index >= 0) this.waiting.splice(index, 1);
		this.models.delete(pending.input.modelRequestId);
		pending.finish(result);
		this.pump();
	}
	drained(id) {
		clearTimeout(this.draining.get(id));
		if (this.draining.delete(id)) this.pump();
	}
	fail(pending, failure, origin = "local", rejected = []) {
		if (pending.sending) {
			pending.deferred = failure;
			return;
		}
		this.settle(pending, pending.issued ? {
			kind: "failed",
			requestId: pending.id,
			connectionId: this.connection.connectionId,
			failure,
			origin,
			rejectedItems: rejected
		} : {
			kind: "not_issued",
			failure
		});
	}
	pump() {
		if (this.dispatching || this.stopped) return;
		this.dispatching = true;
		try {
			while (!this.stopped && this.live.size + this.draining.size < this.connection.limits.maxInflightResolves) {
				const pending = this.waiting.shift();
				if (!pending) break;
				clearTimeout(pending.timer);
				this.live.set(pending.id, pending);
				pending.sending = true;
				pending.deadline = performance.now() + pending.input.timeoutMs;
				try {
					const sent = this.transport.send({
						jsonrpc: "2.0",
						id: pending.id,
						method: "context/resolve",
						params: resolveMapping.toWire({
							...pending.input,
							connectionId: this.connection.connectionId
						})
					});
					pending.issued = sent.kind === "queued";
					pending.sending = false;
					if (pending.deferred) {
						this.fail(pending, pending.deferred);
						continue;
					}
					if (sent.kind === "dropped") {
						this.fail(pending, {
							kind: sent.reason === "closed" ? "transport" : "resource_exhausted",
							reason: sent.reason
						});
						continue;
					}
					if (pending.response) {
						this.response(pending.response);
						if (pending.settled) continue;
					}
					pending.timer = setTimeout(() => this.fail(pending, { kind: "timeout" }), Math.max(1, pending.deadline - performance.now()));
				} catch {
					pending.sending = false;
					this.fail(pending, {
						kind: "protocol",
						code: -32602,
						reason: "outbound_frame"
					});
				}
			}
		} finally {
			this.dispatching = false;
		}
	}
	response(frame) {
		const message = frame.message;
		if (!("id" in message) || typeof message.id !== "string") return;
		const pending = this.live.get(message.id);
		if (!pending) {
			this.drained(message.id);
			return;
		}
		if (pending.sending) {
			pending.response = frame;
			return;
		}
		this.live.delete(pending.id);
		if (performance.now() >= pending.deadline) {
			this.fail(pending, { kind: "timeout" });
			return;
		}
		if ("error" in message) {
			const code = message.error.code;
			const auth = code === -32007 ? authRequirementOf(message.error.data) : void 0;
			this.fail(pending, auth ? {
				kind: "auth_required",
				requirement: auth
			} : code === -32006 ? { kind: "timeout" } : code === -32004 ? {
				kind: "denied",
				reason: "scope_denied"
			} : code === -32005 ? {
				kind: "resource_exhausted",
				reason: "remote_limit"
			} : {
				kind: "protocol",
				code,
				reason: "remote_error"
			}, "response");
			return;
		}
		if (!("result" in message)) return;
		try {
			const result = resolveResultMapping.fromWire(message.result);
			if (result.items.length > pending.input.budget.maxItems || frame.itemsArrayBytes === void 0 || frame.itemsArrayBytes > pending.input.budget.maxBytes) throw new Error();
			if (result.items.some((item) => !itemScopeAuthorized(item.scope, pending.input))) {
				this.fail(pending, {
					kind: "denied",
					reason: "item_scope"
				}, "response", rejectedItems(message.result, pending.input));
				return;
			}
			const counts = /* @__PURE__ */ new Map();
			for (const item of result.items) counts.set(item.id, (counts.get(item.id) ?? 0) + 1);
			if ([...counts.values()].some((count) => count > 1)) {
				this.fail(pending, {
					kind: "protocol",
					code: -32602,
					reason: "duplicate_items"
				}, "response", rejectedItems(message.result, pending.input));
				return;
			}
			this.settle(pending, {
				kind: "resolved",
				requestId: pending.id,
				connectionId: this.connection.connectionId,
				items: result.items
			});
		} catch {
			this.fail(pending, {
				kind: "protocol",
				code: -32602,
				reason: "invalid_result"
			}, "response", rejectedItems(message.result, pending.input));
		}
	}
	stale(sessionId) {
		const wasDispatching = this.dispatching;
		this.dispatching = true;
		try {
			for (const pending of [...this.live.values(), ...this.waiting]) if (pending.input.sessionId === sessionId) this.fail(pending, { kind: "stale" });
		} finally {
			this.dispatching = wasDispatching;
		}
		this.pump();
	}
	close(reason) {
		this.stopped = true;
		for (const pending of [...this.live.values(), ...this.waiting]) this.fail(pending, {
			kind: "transport",
			reason
		});
		for (const timer of this.draining.values()) clearTimeout(timer);
		this.draining.clear();
	}
};
//#endregion
//#region ../client/src/connect-client.ts
async function connectClient(manifest, transport, offer, options = {}) {
	const maxPending = capacity(options.maxPending ?? 32);
	const maxRecords = capacity(options.maxRecords ?? 1e4);
	const maxChanges = capacity(options.maxChangesPerSecond ?? 100);
	const manifestSnapshot = configuration(() => manifestMapping.fromWire(manifestMapping.toWire(manifest)));
	const negotiation = await negotiate(manifestSnapshot, transport, prepareOffer(manifestSnapshot, offer), options);
	negotiation.release();
	return readyClient(negotiation.connection, transport, options, maxPending, maxRecords, maxChanges, negotiation.buffered);
}
function readyClient(connection, transport, options, maxPending, maxRecords, maxChanges, buffered) {
	const pending = new PendingResolves(connection, transport, maxPending);
	let state = "ready";
	let closure;
	const closedListeners = /* @__PURE__ */ new Set();
	const changeListeners = /* @__PURE__ */ new Set();
	const sessions = /* @__PURE__ */ new Map();
	const ended = /* @__PURE__ */ new Set();
	const changes = /* @__PURE__ */ new Map();
	const events = /* @__PURE__ */ new Map();
	const receipts = /* @__PURE__ */ new Map();
	const sequences = /* @__PURE__ */ new Map();
	let offFrame = () => {};
	let offClose = () => {};
	let diagnostics = 0;
	let windowStart = performance.now();
	let changeCount = 0;
	function diagnose(code) {
		if (diagnostics++ < 100) try {
			options.diagnostics?.(code);
		} catch {}
	}
	function finish(reason) {
		if (closure) return;
		state = "closed";
		closure = {
			connectionId: connection.connectionId,
			reason
		};
		pending.close(reason);
		offFrame();
		offClose();
		options.signal?.removeEventListener("abort", abort);
		for (const listener of closedListeners) try {
			listener(closure);
		} catch {
			diagnose("listener_error");
		}
		closedListeners.clear();
		changeListeners.clear();
		sessions.clear();
		changes.clear();
		events.clear();
		receipts.clear();
		sequences.clear();
		ended.clear();
	}
	function fence(reason) {
		if (state !== "ready") return;
		state = "closing";
		pending.close(reason);
		transport.close(reason === "queue_full" ? "queue_full" : "protocol_error");
		finish(reason);
	}
	function abort() {
		fence("cancelled");
	}
	function observe(id, scope) {
		if (!sessions.has(id) && sessions.size >= maxRecords) {
			fence("session_limit");
			return false;
		}
		const old = sessions.get(id);
		if (old && scope && !sameScope(old, scope)) return false;
		sessions.set(id, scope ?? old);
		return true;
	}
	function changed(change) {
		if (state !== "ready" || !connection.profiles.includes("changes-v1") || change.connectionId !== connection.connectionId || !sessions.has(change.sessionId) || ended.has(change.sessionId)) {
			fence("invalid_change");
			return;
		}
		const hash = createHash("sha256").update(canonicalValue(change)).digest("hex");
		const previous = changes.get(change.changeId);
		if (previous !== void 0) {
			if (previous !== hash) fence("changed_duplicate");
			return;
		}
		const now = performance.now();
		if (now - windowStart >= 1e3) {
			windowStart = now;
			changeCount = 0;
		}
		if (++changeCount > maxChanges || changes.size >= maxRecords) {
			fence("change_limit");
			return;
		}
		changes.set(change.changeId, hash);
		for (const listener of changeListeners) try {
			listener(structuredClone(change));
		} catch {
			diagnose("change_listener_error");
			fence("change_listener_error");
			return;
		}
		pending.stale(change.sessionId);
	}
	function receive(frame) {
		if (state !== "ready") return;
		const validation = validateMessage(frame.message);
		if (validation.kind === "close") {
			fence(validation.reason);
			return;
		}
		if (validation.kind === "response") {
			pending.response(frame);
			return;
		}
		if (validation.kind === "valid" && validation.message.method === "context/changed") changed(changeMapping.fromWire(validation.message.params));
		else if (validation.kind === "reject") try {
			transport.send({
				jsonrpc: "2.0",
				id: validation.id,
				error: {
					code: validation.code,
					message: "Unsupported request"
				}
			});
		} catch {
			fence("outbound_frame");
		}
		else if (validation.kind === "ignore" && validation.diagnostic) diagnose(validation.diagnostic);
	}
	for (const frame of buffered) receive(frame);
	offFrame = transport.onFrame(receive);
	offClose = transport.onClosed((c) => finish(c.reason));
	if (closure) {
		offFrame();
		offClose();
	}
	options.signal?.addEventListener("abort", abort, { once: true });
	if (options.signal?.aborted) abort();
	return {
		get negotiated() {
			return structuredClone(connection);
		},
		get state() {
			return state;
		},
		onClosed(listener) {
			if (closure) {
				try {
					listener(closure);
				} catch {
					diagnose("listener_error");
				}
				return () => {};
			}
			if (closedListeners.size >= 32) throw new ConfigurationError("listener_limit");
			closedListeners.add(listener);
			return () => {
				closedListeners.delete(listener);
			};
		},
		onChanged(listener) {
			if (state !== "ready") return () => {};
			if (changeListeners.size >= 32) throw new ConfigurationError("listener_limit");
			changeListeners.add(listener);
			return () => {
				changeListeners.delete(listener);
			};
		},
		resolve(input, resolveOptions = {}) {
			const wire = configuration(() => resolveMapping.toWire({
				...input,
				connectionId: connection.connectionId
			}));
			const snapshot = structuredClone(resolveMapping.fromWire(wire));
			duration(snapshot.timeoutMs);
			duration(resolveOptions.queueTimeoutMs ?? 5e3);
			if (!resolveAuthorized(wire, connection) || ended.has(input.sessionId)) return Promise.resolve({
				kind: "not_issued",
				failure: {
					kind: "denied",
					reason: "unauthorized_request"
				}
			});
			if (state !== "ready") return Promise.resolve({
				kind: "not_issued",
				failure: {
					kind: "transport",
					reason: "closed"
				}
			});
			if (!observe(snapshot.sessionId, snapshot.scope)) return Promise.resolve({
				kind: "not_issued",
				failure: {
					kind: "denied",
					reason: "session_binding"
				}
			});
			return pending.resolve(snapshot, resolveOptions);
		},
		bindSession(sessionId, scope) {
			const id = configuration(() => idSchema.parse(sessionId));
			const binding = configuration(() => scopeSchema.parse(scope));
			if (state !== "ready" || ended.has(id) || binding.kind === "session" && binding.id !== id || !connection.grants.scopes.some((s) => sameScope(s, binding)) || !observe(id, binding)) throw new ConfigurationError("session_binding");
		},
		notifyEvent(event) {
			const wire = configuration(() => eventMapping.toWire({
				connectionId: connection.connectionId,
				event
			}));
			if (!connection.profiles.includes("events-v1")) return { kind: "unsupported" };
			if (!eventAuthorized(wire.event, connection, sessions.get(event.sessionId))) throw new ConfigurationError("event_denied");
			if (state !== "ready") return {
				kind: "dropped",
				reason: "closed"
			};
			const hash = createHash("sha256").update(canonicalValue(wire.event)).digest("hex");
			const previous = events.get(event.eventId);
			if (previous !== void 0) {
				if (previous !== hash) throw new ConfigurationError("event_duplicate");
				return { kind: "queued" };
			}
			if (ended.has(event.sessionId) || event.sequence <= (sequences.get(event.sessionId) ?? 0)) throw new ConfigurationError("event_sequence");
			if (events.size >= maxRecords || !observe(event.sessionId)) {
				fence("event_limit");
				return {
					kind: "dropped",
					reason: "closed"
				};
			}
			const result = configuration(() => transport.send({
				jsonrpc: "2.0",
				method: "events/notify",
				params: wire
			}));
			if (result.kind === "queued") {
				events.set(event.eventId, hash);
				sequences.set(event.sessionId, event.sequence);
				if (event.type === "session.ended") {
					ended.add(event.sessionId);
					pending.stale(event.sessionId);
				}
			}
			return result;
		},
		notifyReceipt(receipt) {
			const wire = configuration(() => receiptMapping.toWire(receipt));
			if (state !== "ready") return {
				kind: "dropped",
				reason: "closed"
			};
			if (receipt.connectionId !== connection.connectionId || !sessions.has(receipt.sessionId)) throw new ConfigurationError("receipt_connection");
			const hash = createHash("sha256").update(canonicalValue(wire)).digest("hex");
			const previous = receipts.get(receipt.receiptId);
			if (previous !== void 0) {
				if (previous !== hash) throw new ConfigurationError("receipt_duplicate");
				return { kind: "queued" };
			}
			if (receipts.size >= maxRecords) {
				fence("receipt_limit");
				return {
					kind: "dropped",
					reason: "closed"
				};
			}
			const result = configuration(() => transport.send({
				jsonrpc: "2.0",
				method: "context/receipt",
				params: wire
			}));
			if (result.kind === "queued") receipts.set(receipt.receiptId, hash);
			return result;
		},
		async close(closeOptions = {}) {
			const drainTimeoutMs = closeOptions.drainTimeoutMs ?? 0;
			if (drainTimeoutMs !== 0) duration(drainTimeoutMs);
			if (state === "closed") return;
			state = "closing";
			pending.close("closed");
			await transport.close("closed", { drainTimeoutMs });
			finish("closed");
		}
	};
}
//#endregion
//#region ../host/src/accounting-workers.ts
var AccountingWorkers = class {
	active = 0;
	limit;
	constructor(limit) {
		this.limit = limit;
	}
	run(work, signal) {
		if (signal.aborted) return Promise.resolve({
			kind: "blocked",
			reason: "count_aborted"
		});
		if (this.active >= this.limit) return Promise.resolve({
			kind: "blocked",
			reason: "accounting_capacity"
		});
		this.active++;
		const underlying = Promise.resolve().then(work).finally(() => {
			this.active--;
		});
		return new Promise((resolve, reject) => {
			const abort = () => {
				signal.removeEventListener("abort", abort);
				resolve({
					kind: "blocked",
					reason: "count_aborted"
				});
			};
			signal.addEventListener("abort", abort, { once: true });
			if (signal.aborted) abort();
			underlying.then(resolve, reject).finally(() => signal.removeEventListener("abort", abort)).catch(() => {});
		});
	}
};
//#endregion
//#region ../host/src/model-adapter.ts
function freezeDeep(value) {
	if (value !== null && typeof value === "object") {
		for (const child of Object.values(value)) freezeDeep(child);
		Object.freeze(value);
	}
	return value;
}
function validMeasurement(input, m) {
	const count = (v) => Number.isSafeInteger(v) && v >= 0;
	return m.snapshot === input && m.rendererRevision === input.rendererRevision && m.tokenizer.id === input.target.tokenizer.id && m.tokenizer.revision === input.target.tokenizer.revision && count(m.fullInputTokens) && count(m.contextContainerTokens) && input.blocks.every((b) => count(m.providerBlockTokens[b.installationId] ?? NaN));
}
//#endregion
//#region ../host/src/select-items.ts
async function selectItems(adapter, requestId, target, baseline, providers, inputLimit, contextLimit, reservedOutput, control) {
	const blocks = providers.map((p) => ({
		installationId: p.installationId,
		items: [...p.items]
	}));
	const budgetOmitted = /* @__PURE__ */ new Set();
	const redundant = /* @__PURE__ */ new Set();
	const tuple = (i) => canonicalValue({
		content: i.content,
		scope: i.scope,
		sourceRefs: i.sourceRefs ?? []
	});
	let iterations = 0;
	const stopped = () => control !== void 0 && (control.signal.aborted || control.clock() >= control.deadline);
	for (;;) {
		if (iterations++ % 8 === 0) await new Promise((resolve) => setTimeout(resolve, 0));
		if (stopped()) return {
			kind: "blocked",
			reason: "count_aborted"
		};
		{
			const seen = /* @__PURE__ */ new Set();
			redundant.clear();
			for (const [index, provider] of providers.entries()) {
				const block = blocks[index];
				if (!block) continue;
				block.items = provider.items.filter((item) => {
					if (budgetOmitted.has(item)) return false;
					const key = tuple(item);
					if (seen.has(key)) {
						redundant.add(item);
						return false;
					}
					seen.add(key);
					return true;
				});
			}
		}
		const input = freezeDeep(adapter.render(requestId, target, baseline, blocks));
		let measurement;
		try {
			measurement = freezeDeep(await adapter.count(input));
		} catch {
			return {
				kind: "blocked",
				reason: "count_failed"
			};
		}
		if (stopped()) return {
			kind: "blocked",
			reason: "count_aborted"
		};
		if (!validMeasurement(input, measurement) || input.requestId !== requestId || canonicalValue(input.target) !== canonicalValue(target) || canonicalValue(input.baseline) !== canonicalValue(baseline) || canonicalValue(input.blocks.map((b) => ({
			installationId: b.installationId,
			items: b.items
		}))) !== canonicalValue(blocks) || input.rendererRevision !== adapter.rendererRevision) return {
			kind: "blocked",
			reason: "counter_identity_mismatch"
		};
		const over = providers.find((p) => (measurement.providerBlockTokens[p.installationId] ?? Infinity) > p.maxTokens || p.maxTokens === 0 && (blocks.find((b) => b.installationId === p.installationId)?.items.length ?? 0) > 0);
		if (over) {
			const block = blocks.find((b) => b.installationId === over.installationId);
			if (!block?.items.length) return {
				kind: "blocked",
				reason: "provider_wrapper_overflow"
			};
			const removed = block.items.pop();
			if (removed) budgetOmitted.add(removed);
			continue;
		}
		if (measurement.contextContainerTokens <= contextLimit && measurement.fullInputTokens + reservedOutput <= inputLimit) return {
			kind: "prepared",
			input,
			measurement,
			omissions: providers.flatMap((p) => p.items.flatMap((i) => {
				const reason = budgetOmitted.has(i) ? "budget" : redundant.has(i) ? "redundancy" : void 0;
				return reason ? [{
					installationId: p.installationId,
					id: i.id,
					reason
				}] : [];
			}))
		};
		const removable = blocks.findLast((b) => b.items.length > 0);
		if (!removable) return {
			kind: "blocked",
			reason: "mandatory_baseline_overflow"
		};
		const removed = removable.items.pop();
		if (removed) budgetOmitted.add(removed);
	}
}
//#endregion
//#region ../host/src/receipt-ledger.ts
function makeReceipt(contribution, sessionId, modelRequestId, disposition, exact, prepared) {
	const result = contribution.result;
	if (result.kind === "not_issued") return;
	const selected = prepared?.input.blocks.find((b) => b.installationId === contribution.installationId)?.items ?? [];
	const included = new Set(selected.map((i) => i.id));
	const items = result.kind === "resolved" ? result.items.map((item, index) => ({
		id: item.id,
		...contribution.statuses.get(index) ?? (!included.has(item.id) ? {
			status: "omitted",
			reason: "budget"
		} : contribution.abandoned || disposition.kind === "not_submitted" ? {
			status: "omitted",
			reason: "aborted"
		} : { status: disposition.kind === "unknown" ? "unknown" : "included" })
	})) : result.rejectedItems;
	const outcome = contribution.abandoned || disposition.kind === "not_submitted" ? "aborted" : disposition.kind === "unknown" ? "unknown" : selected.length ? "dispatched" : "no_context";
	const m = prepared?.measurement;
	return {
		receiptId: crypto.randomUUID(),
		connectionId: result.connectionId,
		sessionId,
		modelRequestId,
		resolveRequestId: result.requestId,
		outcome,
		items,
		...exact && m ? { accounting: {
			tokenizer: m.tokenizer,
			rendererRevision: m.rendererRevision,
			providerBlockTokens: m.providerBlockTokens[contribution.installationId] ?? 0,
			contextContainerTokens: m.contextContainerTokens,
			fullInputTokens: m.fullInputTokens
		} } : {}
	};
}
//#endregion
//#region ../host/src/project-input.ts
function projectInput(input, connection) {
	const wire = inputMapping.toWire(input);
	return inputMapping.fromWire(Object.fromEntries(Object.entries(wire).filter(([key]) => connection.grants.inputFields.some((field) => field === key))));
}
//#endregion
//#region ../host/src/create-host.ts
function positive(n) {
	if (!Number.isSafeInteger(n) || n < 1 || n > 2147483647) throw new ConfigurationError("invalid_limit");
	return n;
}
function createContextHost(options) {
	const clock = options.clock ?? (() => performance.now());
	const maxSessions = positive(options.limits?.maxSessions ?? 1e4);
	const accounting = new AccountingWorkers(positive(options.limits?.maxAccountingWorkers ?? 4));
	const dispositionTimeout = positive(options.limits?.dispositionTimeoutMs ?? 5e3);
	const providers = [];
	const sessions = /* @__PURE__ */ new Map();
	const sessionIds = /* @__PURE__ */ new Set();
	let closed = false;
	let diagnostics = 0;
	const diagnose = (code) => {
		if (diagnostics++ < 100) try {
			options.diagnostics?.(code);
		} catch {}
	};
	for (const binding of [...options.providers].sort((a, b) => a.order - b.order)) {
		idSchema.parse(binding.installationId);
		counterSchema.parse(binding.order);
		counterSchema.parse(binding.maxTokens);
		counterSchema.parse(binding.maxItems);
		counterSchema.parse(binding.maxBytes);
		positive(binding.timeoutMs);
		if (providers.some((p) => p.binding.installationId === binding.installationId) || binding.client.negotiated.installationId !== binding.installationId) throw new ConfigurationError("invalid_provider");
		const p = {
			binding: { ...binding },
			client: binding.client,
			epoch: 0,
			revoked: false,
			authRequired: false,
			generations: /* @__PURE__ */ new Map(),
			controllers: /* @__PURE__ */ new Set(),
			unsubscribe: () => {}
		};
		providers.push(p);
		subscribe(p, sessionIds, sessions);
	}
	function openSession(binding) {
		const sessionId = idSchema.parse(binding.sessionId);
		const scope = scopeSchema.parse(binding.scope);
		if (closed || sessionIds.has(sessionId) || sessionIds.size >= maxSessions || scope.kind === "session" && scope.id !== sessionId) throw new ConfigurationError("session_unavailable");
		let alive = true;
		let busy = false;
		let sequence = 0;
		const lifetime = new AbortController();
		for (const p of providers) p.generations.set(sessionId, 0);
		async function dispatch(raw, attempt) {
			const modelRequestId = crypto.randomUUID();
			positive(attempt.deadlineMs);
			raw.baseline.forEach((value) => {
				scalarStringSchema.parse(value);
			});
			inputMapping.toWire(raw.currentInput);
			raw.currentInputTruncations?.forEach((t) => {
				truncationSchema.parse(t);
			});
			idSchema.parse(raw.target.id);
			tokenizerSchema.parse(raw.target.tokenizer);
			counterSchema.parse(raw.inputLimit);
			counterSchema.parse(raw.contextLimit);
			counterSchema.parse(raw.reservedOutputTokens);
			raw.causeEventIds.forEach((id) => {
				idSchema.parse(id);
			});
			if (busy || !alive || closed) return {
				kind: "not_submitted",
				modelRequestId,
				reason: "session_unavailable",
				receipts: []
			};
			const input = freezeDeep(structuredClone(raw));
			busy = true;
			const deadline = clock() + attempt.deadlineMs;
			const timerController = new AbortController();
			const timer = setTimeout(() => timerController.abort(), attempt.deadlineMs);
			const signal = AbortSignal.any([
				lifetime.signal,
				timerController.signal,
				...attempt.signal ? [attempt.signal] : []
			]);
			const contributions = [];
			const snapshots = /* @__PURE__ */ new Map();
			let prepared;
			let disposition = {
				kind: "not_submitted",
				reason: "preparation_failed"
			};
			let handedOff = false;
			try {
				await Promise.all(providers.map(async (p) => {
					const generation = p.generations.get(sessionId);
					if (generation === void 0) return;
					const snapshot = {
						epoch: p.epoch,
						generation,
						client: p.client
					};
					snapshots.set(p, snapshot);
					const controller = new AbortController();
					p.controllers.add(controller);
					try {
						const requestSignal = AbortSignal.any([signal, controller.signal]);
						const result = providerDown(p) ? {
							kind: "not_issued",
							failure: {
								kind: "denied",
								reason: "provider_unavailable"
							}
						} : await p.client.resolve({
							sessionId,
							modelRequestId,
							boundary: "model.before_request",
							generation,
							scope,
							causeEventIds: [...input.causeEventIds],
							input: projectInput(input.currentInput, p.client.negotiated),
							truncations: (input.currentInputTruncations ?? []).filter((t) => p.client.negotiated.grants.inputFields.includes(t.field)),
							budget: {
								maxTokens: p.binding.maxTokens,
								maxItems: p.binding.maxItems,
								maxBytes: p.binding.maxBytes,
								tokenizer: input.target.tokenizer
							},
							timeoutMs: Math.max(1, Math.min(p.binding.timeoutMs, Math.ceil(deadline - clock())))
						}, {
							signal: requestSignal,
							queueTimeoutMs: Math.max(1, Math.ceil(deadline - clock()))
						});
						noteAuthFailure(p, result);
						contributions.push({
							installationId: p.binding.installationId,
							result,
							items: result.kind === "resolved" ? result.items : [],
							statuses: /* @__PURE__ */ new Map(),
							abandoned: isAbandoned(result)
						});
					} finally {
						p.controllers.delete(controller);
					}
				}));
				const selections = providers.map((p) => {
					const c = contributions.find((c) => c.installationId === p.binding.installationId);
					const snapshot = snapshots.get(p);
					const items = [];
					if (c && snapshot) {
						if (p.epoch !== snapshot.epoch || p.generations.get(sessionId) !== snapshot.generation || p.client !== snapshot.client || p.client.state !== "ready") c.abandoned = true;
						c.items.forEach((item, index) => {
							if (c.abandoned) {
								c.statuses.set(index, {
									status: "omitted",
									reason: "aborted"
								});
								return;
							}
							if (!(sameScope(item.scope, scope) || item.scope.kind === "session" && item.scope.id === sessionId)) {
								c.statuses.set(index, {
									status: "rejected",
									reason: "scope"
								});
								return;
							}
							items.push(item);
						});
					}
					return {
						installationId: p.binding.installationId,
						maxTokens: p.binding.maxTokens,
						items
					};
				});
				const failed = providers.find((p) => p.binding.required && !contributions.some((c) => c.installationId === p.binding.installationId && c.result.kind === "resolved" && !c.abandoned));
				if (failed) disposition = {
					kind: "not_submitted",
					reason: "required_provider:" + failed.binding.installationId
				};
				else if (signal.aborted) disposition = {
					kind: "not_submitted",
					reason: "aborted"
				};
				else {
					const selection = await accounting.run(() => selectItems(options.adapter, modelRequestId, input.target, input.baseline, selections, input.inputLimit, input.contextLimit, input.reservedOutputTokens, {
						signal,
						deadline,
						clock
					}), signal);
					if (selection.kind === "blocked") disposition = {
						kind: "not_submitted",
						reason: selection.reason
					};
					else {
						prepared = selection;
						for (const omission of selection.omissions) {
							const c = contributions.find((c) => c.installationId === omission.installationId);
							const index = c?.items.findIndex((i) => i.id === omission.id);
							if (c && index !== void 0 && index >= 0) c.statuses.set(index, {
								status: "omitted",
								reason: omission.reason
							});
						}
						if (providers.map((p) => {
							const snapshot = snapshots.get(p);
							const block = selection.input.blocks.find((b) => b.installationId === p.binding.installationId);
							const invalid = !snapshot || p.revoked || p.epoch !== snapshot.epoch || p.client !== snapshot.client || p.client.state !== "ready" || p.generations.get(sessionId) !== snapshot.generation;
							if (invalid) {
								const contribution = contributions.find((c) => c.installationId === p.binding.installationId);
								if (contribution) contribution.abandoned = true;
							}
							return invalid && (p.binding.required || (block?.items.length ?? 0) > 0);
						}).some(Boolean) || signal.aborted || !alive || closed || clock() >= deadline) {
							for (const c of contributions) c.abandoned = true;
							disposition = {
								kind: "not_submitted",
								reason: "dispatch_fenced"
							};
						} else {
							const ticket = options.adapter.handoff(selection.input);
							handedOff = true;
							disposition = await boundedDisposition(ticket.disposition, dispositionTimeout, {
								kind: "unknown",
								reason: "disposition_timeout"
							});
						}
					}
				}
			} catch {
				disposition = handedOff ? {
					kind: "unknown",
					reason: "disposition_failed"
				} : {
					kind: "not_submitted",
					reason: "preparation_failed"
				};
				diagnose("preparation_failed");
			} finally {
				clearTimeout(timer);
				timerController.abort();
				busy = false;
				if (!alive) cleanup();
			}
			const receipts = [];
			for (const c of contributions) {
				if (!handedOff && c.result.kind === "resolved" && !prepared) c.items.forEach((_item, index) => {
					if (!c.statuses.has(index)) c.statuses.set(index, {
						status: "omitted",
						reason: "aborted"
					});
				});
				const receipt = makeReceipt(c, sessionId, modelRequestId, disposition, options.adapter.exactAccounting, prepared);
				if (!receipt) continue;
				receipts.push(receipt);
				const p = providers.find((p) => p.binding.installationId === c.installationId);
				const original = p ? snapshots.get(p) : void 0;
				try {
					if (p && original?.client.negotiated.connectionId === receipt.connectionId) {
						if (original.client.notifyReceipt(receipt).kind !== "queued") diagnose("receipt_lost");
					}
				} catch {
					diagnose("receipt_lost");
				}
			}
			return {
				...disposition,
				modelRequestId,
				receipts
			};
		}
		function cleanup() {
			sessions.delete(sessionId);
			for (const p of providers) p.generations.delete(sessionId);
		}
		async function end() {
			if (!alive) return;
			alive = false;
			lifetime.abort();
			if (!busy) cleanup();
		}
		const session = {
			sessionId,
			dispatch,
			end,
			notify(event) {
				if (!alive || event.sessionId !== sessionId || event.sequence <= sequence) throw new ConfigurationError("invalid_event");
				sequence = event.sequence;
				for (const p of providers) {
					if (p.revoked || p.client.state !== "ready" || !p.client.negotiated.profiles.includes("events-v1") || !p.client.negotiated.grants.events.includes(event.type) || !p.client.negotiated.grants.scopes.some((s) => sameScope(s, scope))) continue;
					const truncations = event.truncations.filter((t) => p.client.negotiated.grants.inputFields.includes(t.field));
					try {
						p.client.bindSession(sessionId, scope);
						if (event.type === "tool.completed") {
							const { outcome, ...data } = event.data;
							p.client.notifyEvent({
								...event,
								data: {
									...projectInput(data, p.client.negotiated),
									outcome
								},
								truncations
							});
						} else p.client.notifyEvent({
							...event,
							data: projectInput(event.data, p.client.negotiated),
							truncations
						});
					} catch {
						diagnose("event_denied");
					}
				}
			}
		};
		sessionIds.add(sessionId);
		sessions.set(sessionId, {
			end,
			ended: () => !alive
		});
		return session;
	}
	return {
		openSession,
		revoke(id) {
			const p = providers.find((p) => p.binding.installationId === id);
			if (p) {
				p.revoked = true;
				p.client.close();
				fenceProvider(p);
			}
		},
		replaceClient(id, client) {
			const p = providers.find((p) => p.binding.installationId === id);
			if (!p || p.revoked || client.negotiated.installationId !== id) throw new ConfigurationError("invalid_reconnect");
			p.unsubscribe();
			p.client.close();
			fenceProvider(p);
			p.client = client;
			subscribe(p, sessionIds, sessions);
		},
		async close(closeOptions) {
			if (closed) return;
			closed = true;
			await Promise.all([...sessions.values()].map((s) => s.end()));
			await Promise.all(providers.map(async (p) => {
				fenceProvider(p);
				p.unsubscribe();
				p.generations.clear();
				await p.client.close(closeOptions);
			}));
			sessions.clear();
			sessionIds.clear();
		}
	};
}
//#endregion
//#region ../transport-stdio/src/stream-options.ts
function validateStreamOptions(options) {
	for (const value of [options.maxQueuedBytes ?? 1048576, options.maxListeners ?? 32]) if (!Number.isSafeInteger(value) || value < 1) throw new TypeError("invalid_limits");
	const diagnostics = options.maxDiagnostics ?? 100;
	if (!Number.isSafeInteger(diagnostics) || diagnostics < 0) throw new TypeError("invalid_limits");
}
//#endregion
//#region ../transport-stdio/src/frame-reader.ts
var FrameReader = class {
	buffer = /* @__PURE__ */ new Uint8Array(0);
	length = 0;
	limit;
	failed = false;
	constructor(maxFrameBytes = 65536) {
		this.limit = this.validate(maxFrameBytes);
	}
	validate(value) {
		if (!Number.isSafeInteger(value) || value < 1 || value > 16777216) throw new ProtocolError("invalid_limits");
		return value;
	}
	setLimit(value) {
		this.limit = this.validate(value);
		if (this.length > this.limit) throw new ProtocolError("frame_too_large");
	}
	push(chunk, onFrame) {
		if (this.failed) throw new ProtocolError("reader_closed");
		try {
			let start = 0;
			for (let i = 0; i < chunk.length; i++) if (chunk[i] === 10) {
				this.append(chunk.subarray(start, i));
				const size = this.length;
				const bytes = this.buffer.subarray(0, size);
				this.length = 0;
				onFrame(decodeFrame(bytes, { maxFrameBytes: this.limit }));
				start = i + 1;
			}
			this.append(chunk.subarray(start));
		} catch (error) {
			this.failed = true;
			throw error;
		}
	}
	append(bytes) {
		const size = this.length + bytes.length;
		if (size > this.limit) throw new ProtocolError("frame_too_large");
		if (size > this.buffer.length) {
			const next = new Uint8Array(Math.min(this.limit, Math.max(size, this.buffer.length * 2, 1024)));
			next.set(this.buffer.subarray(0, this.length));
			this.buffer = next;
		}
		this.buffer.set(bytes, this.length);
		this.length = size;
	}
	end() {
		this.failed = true;
		if (this.length !== 0) throw new ProtocolError("unterminated_frame");
	}
};
//#endregion
//#region ../transport-stdio/src/frame-writer.ts
var FrameWriter = class {
	pendingBytes = 0;
	closed = false;
	limit = 65536;
	output;
	maxQueuedBytes;
	onFailure;
	idlers = [];
	constructor(output, maxQueuedBytes, onFailure) {
		this.output = output;
		this.maxQueuedBytes = maxQueuedBytes;
		this.onFailure = onFailure;
		if (!Number.isSafeInteger(maxQueuedBytes) || maxQueuedBytes < 1) throw new TypeError("invalid_queue_limit");
	}
	setLimit(limit) {
		this.limit = limit;
	}
	send(message) {
		if (this.closed) return {
			kind: "dropped",
			reason: "closed"
		};
		const bytes = encodeFrame(message, { maxFrameBytes: this.limit });
		const admissionLimit = message !== null && typeof message === "object" && "method" in message && (message.method === "events/notify" || message.method === "context/receipt") ? this.maxQueuedBytes - Math.min(65536, Math.floor(this.maxQueuedBytes / 4)) : this.maxQueuedBytes;
		if (this.pendingBytes + bytes.byteLength > admissionLimit) return {
			kind: "dropped",
			reason: "queue_full"
		};
		this.pendingBytes += bytes.byteLength;
		try {
			this.output.write(bytes, (error) => {
				this.release(bytes.byteLength);
				if (error) this.onFailure();
			});
		} catch {
			this.release(bytes.byteLength);
			this.onFailure();
		}
		return { kind: "queued" };
	}
	close() {
		this.closed = true;
	}
	idle() {
		if (this.pendingBytes === 0) return Promise.resolve();
		return new Promise((resolve) => this.idlers.push(resolve));
	}
	release(n) {
		this.pendingBytes -= n;
		if (this.pendingBytes !== 0) return;
		for (const f of this.idlers.splice(0)) f();
	}
};
//#endregion
//#region ../transport-stdio/src/serve-streams.ts
function within(work, ms) {
	return new Promise((resolve) => {
		const timer = setTimeout(resolve, Math.max(0, ms));
		const done = () => {
			clearTimeout(timer);
			resolve();
		};
		work.then(done, done);
	});
}
function serveStreams(input, output, options = {}) {
	validateStreamOptions(options);
	const reader = new FrameReader();
	const frames = /* @__PURE__ */ new Set();
	const closures = /* @__PURE__ */ new Set();
	let closure;
	let draining = false;
	let settle = () => {};
	const settled = new Promise((resolve) => {
		settle = resolve;
	});
	let diagnosticCount = 0;
	const listenerLimit = options.maxListeners ?? 32;
	const diagnosticLimit = options.maxDiagnostics ?? 100;
	if (!Number.isSafeInteger(listenerLimit) || listenerLimit < 1 || !Number.isSafeInteger(diagnosticLimit) || diagnosticLimit < 0) throw new TypeError("invalid_limits");
	const diagnose = (code) => {
		if (diagnosticCount++ < diagnosticLimit) try {
			options.diagnostics?.(code);
		} catch {}
	};
	const writer = new FrameWriter(output, options.maxQueuedBytes ?? 1048576, () => finish({ reason: "io_error" }));
	function finish(value) {
		if (closure) return;
		closure = value;
		writer.close();
		input.pause();
		input.off("data", onData);
		input.off("end", onEnd);
		output.destroy();
		input.destroy();
		settle();
		for (const listener of closures) try {
			listener(value);
		} catch {
			diagnose("listener_error");
		}
		frames.clear();
		closures.clear();
	}
	function onData(chunk) {
		if (closure) return;
		if (!(chunk instanceof Uint8Array)) {
			finish({
				reason: "protocol_error",
				code: "non_byte_stream"
			});
			return;
		}
		try {
			reader.push(chunk, (frame) => {
				if (closure) return;
				for (const listener of frames) {
					if (closure) break;
					try {
						listener(frame);
					} catch {
						diagnose("listener_error");
					}
				}
			});
		} catch (error) {
			finish({
				reason: "protocol_error",
				code: error instanceof ProtocolError ? error.code : "invalid_frame"
			});
		}
	}
	function onEnd() {
		try {
			reader.end();
			finish({ reason: "eof" });
		} catch {
			finish({
				reason: "protocol_error",
				code: "unterminated_frame"
			});
		}
	}
	function onInputClose() {
		if (!closure) onEnd();
	}
	function onOutputClose() {
		finish({ reason: "io_error" });
	}
	async function drain(value, ms) {
		draining = true;
		const deadline = performance.now() + ms;
		const left = () => deadline - performance.now();
		writer.close();
		input.off("data", onData);
		input.off("end", onEnd);
		input.off("close", onInputClose);
		input.resume();
		await within(Promise.race([writer.idle(), settled]), left());
		output.off("close", onOutputClose);
		const flushed = new Promise((resolve) => {
			output.once("finish", resolve);
			output.once("close", resolve);
		});
		try {
			output.end();
		} catch {}
		await within(Promise.race([flushed, settled]), left());
		finish(value);
	}
	input.on("error", () => finish({ reason: "io_error" }));
	output.on("error", () => finish({ reason: "io_error" }));
	input.on("end", onEnd);
	input.on("close", onInputClose);
	output.on("close", onOutputClose);
	input.pause();
	return {
		get state() {
			return closure || draining ? "closed" : "open";
		},
		onFrame(listener) {
			if (closure) return () => {};
			if (frames.size >= listenerLimit) throw new TypeError("listener_limit");
			frames.add(listener);
			if (frames.size === 1) {
				input.on("data", onData);
				input.resume();
			}
			return () => {
				frames.delete(listener);
				if (frames.size === 0) {
					input.pause();
					input.off("data", onData);
				}
			};
		},
		onClosed(listener) {
			if (closure) {
				try {
					listener(closure);
				} catch {
					diagnose("listener_error");
				}
				return () => {};
			}
			if (closures.size >= listenerLimit) throw new TypeError("listener_limit");
			closures.add(listener);
			return () => {
				closures.delete(listener);
			};
		},
		send(message) {
			return writer.send(message);
		},
		setLimits(limits) {
			if (closure) throw new ProtocolError("transport_closed");
			try {
				reader.setLimit(limits.maxFrameBytes);
				writer.setLimit(limits.maxFrameBytes);
			} catch (error) {
				finish({
					reason: "protocol_error",
					code: "invalid_limits"
				});
				throw error;
			}
		},
		async close(reason = "closed", options = {}) {
			const ms = options.drainTimeoutMs ?? 0;
			if (closure || draining || ms <= 0) {
				finish({ reason });
				await settled;
				return;
			}
			await drain({ reason }, ms);
		}
	};
}
//#endregion
//#region ../transport-stdio/src/connect-process.ts
var ProcessStartError = class extends Error {
	constructor() {
		super("process_start_failed");
		this.name = "ProcessStartError";
	}
};
async function connectProcess(options) {
	if (!options.command || !isAbsolute(options.cwd) || options.env === void 0 || !Array.isArray(options.args)) throw new TypeError("invalid_process_options");
	validateStreamOptions(options);
	const killTimeout = options.killTimeoutMs ?? 1e3;
	const stderrLimit = options.maxStderrBytes ?? 8192;
	if (!Number.isSafeInteger(killTimeout) || killTimeout < 0 || killTimeout > 6e4 || !Number.isSafeInteger(stderrLimit) || stderrLimit < 0) throw new TypeError("invalid_limits");
	const env = Object.create(null);
	for (const [key, value] of Object.entries(options.env)) {
		if (typeof value !== "string" || key.includes("=") || key.includes(String.fromCharCode(0)) || value.includes(String.fromCharCode(0))) throw new TypeError("invalid_environment");
		env[key] = value;
	}
	const child = spawn(options.command, [...options.args], {
		cwd: options.cwd,
		env,
		shell: false,
		stdio: [
			"pipe",
			"pipe",
			"pipe"
		]
	});
	let transport;
	let exited = false;
	let draining = false;
	let stderrBytes = 0;
	let terminateTimer;
	const reaped = new Promise((resolve) => child.once("close", () => {
		exited = true;
		if (terminateTimer) clearTimeout(terminateTimer);
		resolve();
	}));
	const started = new Promise((resolve, reject) => {
		child.once("spawn", resolve);
		child.on("error", () => {
			transport?.close("io_error");
			reject(new ProcessStartError());
		});
	});
	function terminate() {
		child.stdin.destroy();
		child.stdout.destroy();
		child.stderr.destroy();
		if (exited || terminateTimer) return;
		terminateTimer = setTimeout(() => {
			if (!exited) child.kill("SIGKILL");
		}, killTimeout);
	}
	try {
		transport = serveStreams(child.stdout, child.stdin, options);
		const connected = transport;
		child.stderr.on("data", (chunk) => {
			if (!(chunk instanceof Uint8Array)) return;
			const before = stderrBytes;
			stderrBytes = Math.min(stderrLimit, stderrBytes + chunk.byteLength);
			if (stderrBytes > before) try {
				options.stderr?.(chunk.subarray(0, stderrBytes - before));
			} catch {}
			if (before < stderrLimit && stderrBytes === stderrLimit) try {
				options.diagnostics?.("stderr_limit_reached");
			} catch {}
		});
		child.stderr.on("error", () => {});
		child.once("exit", () => {
			exited = true;
			connected.close("process_exit");
		});
		connected.onClosed(() => {
			if (!draining) terminate();
		});
		await started;
		return {
			...connected,
			get state() {
				return connected.state;
			},
			async close(reason, closeOptions = {}) {
				const ms = closeOptions.drainTimeoutMs ?? 0;
				if (ms > 0 && connected.state === "open") {
					const deadline = performance.now() + ms;
					draining = true;
					await connected.close(reason, closeOptions);
					await within(reaped, deadline - performance.now());
					draining = false;
					terminate();
				} else await connected.close(reason);
				await reaped;
			}
		};
	} catch (error) {
		terminate();
		await started.catch(() => {});
		await reaped;
		throw error;
	}
}
//#endregion
//#region src/harness-config.ts
const BOUNDARY = "model.before_request";
function registryPath(env = process.env) {
	if (env.ACLP_SERVERS) return env.ACLP_SERVERS;
	const base = env.XDG_CONFIG_HOME || join(homedir(), ".config");
	return join(base, "aclp", "servers.json");
}
function record(val) {
	if (val === null || typeof val !== "object" || Array.isArray(val)) throw new TypeError("expected_object");
	return Object.fromEntries(Object.entries(val));
}
function count(val, fallback) {
	if (val === void 0) return fallback;
	if (typeof val !== "number" || !Number.isSafeInteger(val) || val < 1) throw new TypeError("invalid_number");
	return val;
}
function strings(val) {
	if (!Array.isArray(val) || val.some((x) => typeof x !== "string")) throw new TypeError("invalid_strings");
	return val.map(String);
}
function subset(granted, requested) {
	return granted.every((x) => requested.includes(x));
}
function parseEntry(raw, profiles) {
	const v = record(raw);
	const id = idSchema.parse(v.id);
	const manifest = manifestMapping.fromWire(v.manifest);
	const grants = grantsMapping.fromWire(v.grants);
	const env = Object.fromEntries(Object.entries(record(v.env ?? {})).map(([k, x]) => {
		if (typeof x !== "string") throw new TypeError("invalid_env");
		return [k, x];
	}));
	const budget = record(v.budget ?? {});
	const unsupported = [...manifest.requires.boundaries.filter((b) => b !== BOUNDARY), ...manifest.requires.profiles.filter((p) => !profiles.includes(p))];
	if (unsupported.length) throw new Error("requires " + unsupported.join(", "));
	const scope = grants.scopes.find((s) => s.kind === "project");
	if (!subset(grants.events, manifest.requests.events) || !subset(grants.inputFields, manifest.requests.inputFields) || !grants.scopes.every((s) => manifest.requests.scopes.some((r) => sameScope(r, s))) || !scope) throw new Error("grants exceed the manifest requests");
	return {
		id,
		installationId: idSchema.parse(v.installation_id),
		manifest,
		env,
		grants,
		scope: {
			kind: "project",
			id: scope.id
		},
		harnesses: strings(v.harnesses ?? []),
		order: count(v.order, 1),
		required: v.required === true,
		timeoutMs: count(v.timeout_ms, 4e3),
		budget: {
			maxItems: count(budget.max_items, 8),
			maxBytes: count(budget.max_bytes, 8192),
			maxTokens: count(budget.max_tokens, 2e3)
		}
	};
}
function readRegistry(path, harness, profiles, warn) {
	let raw;
	try {
		raw = JSON.parse(readFileSync(path, "utf8"));
	} catch (err) {
		if (!(err instanceof Error && "code" in err && err.code === "ENOENT")) warn(`aclp: cannot read ${path}`);
		return [];
	}
	let servers;
	try {
		const doc = record(raw);
		if (doc.version !== 1 || !Array.isArray(doc.servers)) throw new Error();
		servers = doc.servers;
	} catch {
		warn(`aclp: ${path} is not a version 1 registry`);
		return [];
	}
	return parseServers(servers, harness, profiles, warn);
}
function parseServers(servers, harness, profiles, warn) {
	const entries = [];
	for (const [idx, raw] of servers.entries()) {
		const label = raw && typeof raw === "object" && "id" in raw && typeof raw.id === "string" ? raw.id : String(idx);
		try {
			const entry = parseEntry(raw, profiles);
			if (!entry.harnesses.includes(harness)) continue;
			if (entries.some((e) => e.installationId === entry.installationId)) throw new Error("duplicate installation_id");
			entries.push(entry);
		} catch (err) {
			warn(`aclp: skipping server ${label}: ${err instanceof Error && err.name === "Error" && err.message ? err.message : "invalid entry"}`);
		}
	}
	return entries.sort((a, b) => a.order - b.order);
}
//#endregion
//#region src/connect-servers.ts
const VERSION = "0.1.0";
const MAX_FRAME_BYTES = 1048576;
function baseEnv(env) {
	const out = {};
	for (const k of ["PATH", "HOME"]) {
		const v = env[k];
		if (v !== void 0) out[k] = v;
	}
	return out;
}
async function connectServer(entry, opts) {
	const { manifest } = entry;
	const tag = `[${entry.id}] `;
	const transport = await connectProcess({
		command: manifest.transport.command,
		args: manifest.transport.args,
		cwd: opts.cwd,
		env: {
			...baseEnv(opts.env ?? process.env),
			...entry.env
		},
		killTimeoutMs: 200,
		maxStderrBytes: 4096,
		stderr: (chunk) => {
			const text = Buffer.from(chunk).toString("utf8").trimEnd();
			if (text) opts.warn(tag + text.split("\n").join("\n" + tag));
		}
	});
	const remaining = Math.floor(opts.deadline - performance.now());
	try {
		return await connectClient(manifest, transport, {
			versions: ["0.1"],
			installationId: entry.installationId,
			host: {
				name: opts.host,
				version: VERSION
			},
			capabilities: {
				boundaries: [BOUNDARY],
				profiles: opts.profiles.filter((p) => manifest.requests.profiles.includes(p)),
				residency: opts.residency
			},
			grants: entry.grants,
			limits: {
				maxFrameBytes: MAX_FRAME_BYTES,
				maxInflightResolves: 1
			}
		}, { initializeTimeoutMs: Math.max(1, Math.min(2e3, remaining)) });
	} catch (err) {
		await transport.close();
		throw err;
	}
}
async function connectServers(entries, opts) {
	return (await Promise.all(entries.map(async (entry) => {
		try {
			return {
				entry,
				client: await connectServer(entry, opts)
			};
		} catch (err) {
			const why = err instanceof Error && "code" in err && typeof err.code === "string" ? err.code : err instanceof Error ? err.message : "failed";
			opts.warn(`aclp: server ${entry.id} unavailable: ${why}`);
			return;
		}
	}))).filter((r) => r !== void 0);
}
//#endregion
//#region src/memory-provider-filter.mjs
const quote = (value) => `'${value.replaceAll("'", "'\"'\"'")}'`;
const nonempty = (value) => typeof value === "string" && value.length > 0;
const absolute = (value) => typeof value === "string" && isAbsolute(value);
const active = (value) => value && value.enabled !== false && value.disabled !== true;
function json$1(path) {
	try {
		const value = JSON.parse(readFileSync(path, "utf8"));
		return value && typeof value === "object" && !Array.isArray(value) ? value : void 0;
	} catch {
		return;
	}
}
function cursorPayload(payload) {
	return nonempty(payload.cursor_version) && nonempty(payload.conversation_id) && nonempty(payload.generation_id);
}
function nativeConfigs(payload, env) {
	if (!absolute(env.HOME)) return [];
	const roots = Array.isArray(payload.workspace_roots) ? payload.workspace_roots.filter(absolute) : [];
	return [join(env.HOME, ".cursor", "hooks.json"), ...new Set(roots.map((root) => join(root, ".cursor", "hooks.json")))].map(json$1).filter((config) => active(config) && config.version === 1);
}
function unquote(encoded) {
	if (!encoded.startsWith("'") || !encoded.endsWith("'")) return void 0;
	const decoded = encoded.slice(1, -1).replaceAll("'\"'\"'", "'");
	return absolute(decoded) && quote(decoded) === encoded ? decoded : void 0;
}
function nativeCommand(command, event) {
	if (typeof command !== "string") return false;
	const middle = ` hook cursor ${event} --timeout-ms `;
	if (!command.endsWith(" # memory-native:cursor")) return false;
	const split = command.indexOf(middle);
	if (split < 0) return false;
	const remaining = command.slice(split + middle.length, -23);
	const settings = remaining.indexOf(" --settings-file ");
	if (settings < 0) return false;
	const timeout = remaining.slice(0, settings);
	if (!/^\+?[0-9]+$/.test(timeout) || Number(timeout) < 1 || Number(timeout) > 3e4) return false;
	return !!unquote(command.slice(0, split)) && !!unquote(remaining.slice(settings + 17));
}
function installed(configs, event) {
	for (const config of configs) {
		const handlers = config.hooks?.[event];
		if (!Array.isArray(handlers)) continue;
		for (const handler of handlers) {
			if (!active(handler) || handler.type && handler.type !== "command" || handler.matcher && handler.matcher !== "*") continue;
			if (nativeCommand(handler.command, event)) return true;
		}
	}
	return false;
}
function owned(entry) {
	const transport = entry.manifest?.transport;
	return entry.manifest?.server?.id === "memory" && transport?.type === "stdio" && absolute(transport.command) && transport.args?.length === 2 && transport.args[0] === "aclp" && transport.args[1] === "serve";
}
function filterNativeProviders(entries, harness, payload, env = process.env) {
	if (harness !== "claude-code" || !cursorPayload(payload)) return entries;
	const event = {
		UserPromptSubmit: "beforeSubmitPrompt",
		PostToolUse: "postToolUse",
		SessionEnd: "sessionEnd"
	}[payload.hook_event_name];
	if (!event || !installed(nativeConfigs(payload, env), event)) return entries;
	return entries.filter((entry) => !owned(entry));
}
function parsePayload(text) {
	try {
		const val = JSON.parse(text);
		if (val && typeof val === "object" && !Array.isArray(val)) return Object.fromEntries(Object.entries(val));
	} catch {}
	return {};
}
function readPayload(input) {
	return new Promise((resolve) => {
		const chunks = [];
		let len = 0;
		let done = false;
		const finish = (val) => {
			if (done) return;
			done = true;
			input.off("data", onData);
			input.pause();
			resolve(val);
		};
		const onData = (chunk) => {
			const buf = typeof chunk === "string" ? Buffer.from(chunk) : chunk;
			len += buf.byteLength;
			if (len > 1048576) {
				finish({});
				return;
			}
			chunks.push(buf);
		};
		input.on("data", onData);
		input.once("end", () => finish(parsePayload(Buffer.concat(chunks).toString("utf8"))));
		input.once("error", () => finish({}));
	});
}
function text(payload, key) {
	const val = payload[key];
	return typeof val === "string" && val.length > 0 ? val : void 0;
}
const FACET_CHARS = 160;
let counter = 0;
function hash(...parts) {
	return createHash("sha256").update(parts.join("\0")).digest("hex").slice(0, 32);
}
function nextSequence() {
	counter = (counter + 1) % 1e3;
	return Date.now() * 1e3 + counter;
}
function sessionOf(payload) {
	const id = text(payload, "session_id");
	return id && idSchema.safeParse(id).success ? id : void 0;
}
function json(val) {
	const res = jsonValueSchema.safeParse(val);
	return res.success ? res.data : void 0;
}
function facet(val) {
	if (typeof val === "string") return val.length > FACET_CHARS ? val.slice(0, FACET_CHARS) : val;
	if (Array.isArray(val)) return `array(${val.length})`;
	return val !== null && typeof val === "object" ? "object" : val;
}
function facets(val) {
	if (val === null || typeof val !== "object" || Array.isArray(val)) return facet(val);
	return Object.fromEntries(Object.keys(val).sort().map((k) => [k, facet(val[k] ?? null)]));
}
function toolCallId(payload, session) {
	const given = text(payload, "tool_use_id");
	if (given && idSchema.safeParse(given).success) return given;
	return hash(session, text(payload, "turn_id") ?? "", text(payload, "tool_name") ?? "", canonicalValue(json(payload.tool_input) ?? null));
}
function buildEvents(payload, opts) {
	const session = sessionOf(payload);
	const name = text(payload, "hook_event_name");
	if (!session) return [];
	if (name === "UserPromptSubmit") {
		const prompt = text(payload, "prompt");
		if (!prompt) return [];
		return [{
			eventId: hash(name, session, text(payload, "prompt_id") ?? text(payload, "turn_id") ?? hash("prompt", prompt), "0"),
			sessionId: session,
			sequence: nextSequence(),
			type: "message.received",
			data: { messageText: prompt },
			truncations: []
		}];
	}
	if (name === "PostToolUse") {
		const tool = text(payload, "tool_name");
		if (!tool) return [];
		const call = toolCallId(payload, session);
		const args = json(payload.tool_input);
		return [{
			eventId: hash(name, session, call, "0"),
			sessionId: session,
			sequence: nextSequence(),
			type: "tool.completed",
			toolCallId: call,
			data: {
				toolName: tool,
				...args === void 0 ? {} : { toolArguments: opts.trace ? facets(args) : args },
				outcome: "success"
			},
			truncations: opts.trace && args !== void 0 ? [{
				field: "tool_arguments",
				reason: "policy"
			}] : []
		}];
	}
	return [];
}
function fitEvent(event, maxFrameBytes) {
	if (event.type !== "tool.completed") return event;
	const args = event.data.toolArguments;
	if (args === void 0 || Buffer.byteLength(JSON.stringify(args)) <= maxFrameBytes - 8192) return event;
	const { toolArguments: _, ...data } = event.data;
	return {
		...event,
		data,
		truncations: [...event.truncations.filter((t) => t.field !== "tool_arguments"), {
			field: "tool_arguments",
			reason: "byte_limit"
		}]
	};
}
function grantedData(event, fields) {
	const project = (input) => inputMapping.fromWire(Object.fromEntries(Object.entries(inputMapping.toWire(input)).filter(([k]) => fields.includes(k))));
	const truncations = event.truncations.filter((t) => fields.includes(t.field));
	if (event.type === "tool.completed") {
		const { outcome, ...data } = event.data;
		return {
			...event,
			data: {
				...project(data),
				outcome
			},
			truncations
		};
	}
	return {
		...event,
		data: project(event.data),
		truncations
	};
}
//#endregion
//#region src/hook-model-adapter.ts
const TARGET = {
	id: "harness-hook",
	tokenizer: {
		id: "aclp-hooks-estimate",
		revision: "1"
	}
};
function estimate(text) {
	return Math.ceil(text.length / 4);
}
function attr(val) {
	return val.replaceAll("&", "&amp;").replaceAll("\"", "&quot;").replaceAll("<", "&lt;");
}
function wrap(name, contents) {
	if (!contents.length) return "";
	const body = contents.join("\n\n").replace(/<(\/?aclp-context)/gi, "&lt;$1");
	return `<aclp-context server="${attr(name)}">\n${body}\n</aclp-context>`;
}
function renderer(name, revision) {
	return {
		render(requestId, target, baseline, blocks) {
			const rendered = blocks.map((b) => ({
				installationId: b.installationId,
				items: structuredClone(b.items),
				text: wrap(name, b.items.map((i) => i.content))
			}));
			const context = rendered.map((b) => b.text).filter(Boolean).join("\n\n");
			return {
				requestId,
				target: structuredClone(target),
				rendererRevision: revision,
				baseline: [...baseline],
				blocks: rendered,
				context,
				payload: [...baseline, context].join("\n\n")
			};
		},
		async count(input) {
			return {
				snapshot: input,
				tokenizer: input.target.tokenizer,
				rendererRevision: input.rendererRevision,
				fullInputTokens: estimate(input.payload),
				contextContainerTokens: estimate(input.context),
				providerBlockTokens: Object.fromEntries(input.blocks.map((b) => [b.installationId, estimate(b.text)]))
			};
		}
	};
}
function createHookAdapter(name) {
	let captured = "";
	const revision = "aclp-hooks-1";
	return {
		exactAccounting: false,
		residency: "append_only",
		rendererRevision: revision,
		text: () => captured,
		...renderer(name, revision),
		handoff(input) {
			captured = input.context;
			return { disposition: Promise.resolve({
				kind: "unknown",
				reason: "harness_hook"
			}) };
		}
	};
}
//#endregion
//#region src/run-hook.ts
const CONTINUE = "{\"continue\":true}";
const MAX_CONTEXT_CHARS = 1e4;
const DEFAULT_TIMEOUT_MS = 5e3;
const DEADLINE_MARGIN_MS = 300;
const DISPATCH_MARGIN_MS = 150;
function hookArgs(argv, env = process.env) {
	const { values } = parseArgs({
		args: [...argv],
		strict: false,
		options: {
			harness: { type: "string" },
			config: { type: "string" },
			"timeout-ms": { type: "string" },
			trace: { type: "boolean" },
			"skip-tools": { type: "string" }
		}
	});
	const timeout = Number(values["timeout-ms"]);
	const skip = values["skip-tools"];
	return {
		harness: values.harness === "codex" ? "codex" : "claude-code",
		config: typeof values.config === "string" && values.config ? values.config : registryPath(env),
		timeoutMs: Number.isSafeInteger(timeout) && timeout > DEADLINE_MARGIN_MS ? timeout : DEFAULT_TIMEOUT_MS,
		trace: values.trace === true,
		skipTools: typeof skip === "string" ? skip.split(",").filter((s) => s.length) : []
	};
}
function contextOutput(context) {
	if (!context) return CONTINUE;
	return JSON.stringify({ hookSpecificOutput: {
		hookEventName: "UserPromptSubmit",
		additionalContext: context
	} });
}
function notify(c, session, events) {
	const { negotiated } = c.client;
	const sent = [];
	if (!negotiated.profiles.includes("events-v1")) return sent;
	c.client.bindSession(session, c.entry.scope);
	for (const ev of events) {
		if (!negotiated.grants.events.includes(ev.type)) continue;
		if (c.client.notifyEvent(fitEvent(grantedData(ev, negotiated.grants.inputFields), negotiated.limits.maxFrameBytes)).kind === "queued") sent.push(ev.eventId);
	}
	return sent;
}
async function resolveContext(connected, session, prompt, causes, deadline, hosts) {
	const n = connected.length;
	const share = Math.floor((MAX_CONTEXT_CHARS - 2 * (n - 1)) / n);
	return (await Promise.all(connected.map(async (c) => {
		const adapter = createHookAdapter(c.entry.manifest.server.name);
		const host = createContextHost({
			providers: [{
				installationId: c.entry.installationId,
				client: c.client,
				order: c.entry.order,
				maxTokens: c.entry.budget.maxTokens,
				maxItems: c.entry.budget.maxItems,
				maxBytes: c.entry.budget.maxBytes,
				timeoutMs: c.entry.timeoutMs,
				required: c.entry.required
			}],
			adapter
		});
		hosts.set(c.client, host);
		return (await host.openSession({
			sessionId: session,
			scope: c.entry.scope
		}).dispatch({
			target: TARGET,
			baseline: [],
			currentInput: { currentTask: prompt },
			causeEventIds: causes.get(c.client) ?? [],
			inputLimit: 1e6,
			contextLimit: Math.max(1, Math.floor(share / 4)),
			reservedOutputTokens: 0
		}, { deadlineMs: Math.max(1, Math.floor(deadline - DISPATCH_MARGIN_MS - performance.now())) })).kind === "not_submitted" ? "" : adapter.text();
	}))).filter(Boolean).join("\n\n");
}
async function runHook(opts) {
	const { args, deadline, warn } = opts;
	const payload = await readPayload(opts.stdin);
	const session = sessionOf(payload);
	const prompt = text(payload, "hook_event_name") === "UserPromptSubmit" ? text(payload, "prompt") : void 0;
	const tool = text(payload, "tool_name");
	if (!session || tool && args.skipTools.includes(tool)) {
		opts.emit(CONTINUE);
		return;
	}
	const events = buildEvents(payload, { trace: args.trace });
	const entries = filterNativeProviders(readRegistry(args.config, args.harness, ["events-v1"], warn), args.harness, payload, opts.env ?? process.env).filter((e) => prompt !== void 0 || events.some((ev) => e.grants.events.includes(ev.type)));
	if (!entries.length || !prompt && !events.length) {
		opts.emit(CONTINUE);
		return;
	}
	const cwd = text(payload, "cwd");
	const connected = await connectServers(entries, {
		host: "aclp-harness/" + args.harness,
		cwd: cwd && isAbsolute(cwd) && existsSync(cwd) ? cwd : process.cwd(),
		profiles: ["events-v1"],
		residency: "append_only",
		deadline,
		warn,
		...opts.env ? { env: opts.env } : {}
	});
	const causes = /* @__PURE__ */ new Map();
	for (const c of connected) try {
		causes.set(c.client, notify(c, session, events));
	} catch {
		warn(`aclp: server ${c.entry.id} refused the event`);
	}
	const hosts = /* @__PURE__ */ new Map();
	try {
		const context = prompt ? await resolveContext(connected.filter((c) => c.client.state === "ready"), session, prompt, causes, deadline, hosts) : "";
		opts.emit(contextOutput(context));
	} finally {
		const drainTimeoutMs = Math.max(1, Math.floor(deadline - performance.now()));
		await Promise.all(connected.map((c) => (hosts.get(c.client) ?? c.client).close({ drainTimeoutMs })));
	}
}
//#endregion
//#region src/aclp-hook.ts
const args = hookArgs(process.argv.slice(2));
const deadline = performance.now() + args.timeoutMs - 300;
let written = false;
const emit = (output) => {
	if (written) return;
	written = true;
	writeSync(1, output + "\n");
};
const warn = (line) => {
	try {
		writeSync(2, line + "\n");
	} catch {}
};
const timer = setTimeout(() => {
	emit(CONTINUE);
	process.exit(0);
}, Math.max(0, deadline - performance.now()));
try {
	await runHook({
		args,
		stdin: process.stdin,
		deadline,
		emit,
		warn
	});
} catch {
	warn("aclp: hook failed");
}
emit(CONTINUE);
clearTimeout(timer);
process.exit(0);
//#endregion
export {};
