// Tests for cloud R2 key validation, object kinds, and HTTP Range parsing.
import assert from "node:assert/strict";
import { test } from "node:test";
import { isCloudObjectKind, validateCloudKey } from "../cloud/keys.ts";
import { parseByteRange } from "../lib/http.ts";

test("validateCloudKey allows safe relative keys and rejects traversal", () => {
	assert.equal(validateCloudKey("keyring.json"), true);
	assert.equal(validateCloudKey("manifests/490152.wbman"), true);
	assert.equal(validateCloudKey("segs/490152/1764547200000-1764547260000.wbrec"), true);
	assert.equal(validateCloudKey("segs/490152/1764547200000.wbidx"), true);
	assert.equal(validateCloudKey("segs/490152/1764547200000.wbthm"), true);

	assert.equal(validateCloudKey(""), false);
	assert.equal(validateCloudKey("/etc/passwd"), false);
	assert.equal(validateCloudKey("../other-cam/keyring.json"), false);
	assert.equal(validateCloudKey("segs/../keyring.json"), false);
	assert.equal(validateCloudKey("segs//foo.wbrec"), false);
	assert.equal(validateCloudKey("segs/foo bar.wbrec"), false);
	assert.equal(validateCloudKey("a".repeat(201)), false);
});

test("isCloudObjectKind accepts only known kinds", () => {
	for (const kind of ["seg", "idx", "thm", "manifest", "keyring"]) {
		assert.equal(isCloudObjectKind(kind), true);
	}
	assert.equal(isCloudObjectKind("unknown"), false);
	assert.equal(isCloudObjectKind(""), false);
});

test("parseByteRange handles open, closed, suffix, and invalid ranges", () => {
	assert.equal(parseByteRange(null, 1000), null);
	assert.deepEqual(parseByteRange("bytes=0-99", 1000), { offset: 0, length: 100 });
	assert.deepEqual(parseByteRange("bytes=500-", 1000), { offset: 500, length: 500 });
	assert.deepEqual(parseByteRange("bytes=900-5000", 1000), { offset: 900, length: 100 });
	assert.deepEqual(parseByteRange("bytes=-200", 1000), { offset: 800, length: 200 });
	assert.deepEqual(parseByteRange("bytes=-2000", 1000), { offset: 0, length: 1000 });

	assert.equal(parseByteRange("bytes=1000-1005", 1000), "invalid");
	assert.equal(parseByteRange("bytes=500-400", 1000), "invalid");
	assert.equal(parseByteRange("bytes=-", 1000), "invalid");
	assert.equal(parseByteRange("items=0-5", 1000), "invalid");
	assert.equal(parseByteRange("bytes=0-10", 0), "invalid");
});
