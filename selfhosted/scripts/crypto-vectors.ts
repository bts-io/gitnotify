// Run from cloud/: bun ../selfhosted/scripts/crypto-vectors.ts
import { open, seal } from "../../cloud/src/shared/crypto.ts";

const k1 = `v1:${Buffer.alloc(32, 1).toString("base64")}`;
const k2 = `v2:${Buffer.alloc(32, 2).toString("base64")}`;
const vectors = [];
for (const secret of [k1, k2, `${k2},${k1}`]) {
  for (const plaintext of ["", "ASCII test", "こんにちは 🌍 café", "long plaintext ".repeat(1024)]) {
    const sealed = await seal(secret, plaintext);
    if (await open(secret, sealed) !== plaintext) throw new Error("Worker round trip failed");
    vectors.push({ secret, plaintext, sealed });
  }
}
await Bun.write(new URL("../tests/vectors/crypto.json", import.meta.url), `${JSON.stringify(vectors, null, 2)}\n`);
console.log(`Wrote ${vectors.length} Worker crypto vectors`);
