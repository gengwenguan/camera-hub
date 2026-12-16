// Test-only repair-window ablation. Does not modify the production bundle.
import fs from "node:fs/promises";
import path from "node:path";
import {fileURLToPath} from "node:url";
const [out] = process.argv.slice(2);
if (!out) throw Error("Usage: node window-bundle.mjs /outside/checkout/receiver350.js");
const web = new URL("../../../web-src/", import.meta.url);
const work = fileURLToPath(web), output = path.resolve(out);
const checkout = path.dirname(path.resolve(work));
if (output === checkout || output.startsWith(checkout + path.sep))
  throw Error("Write the experimental build outside the checkout.");
const {build} = await import(new URL("node_modules/esbuild/lib/main.js", web));
const {relayDatagramBuffer} = await import(new URL("relay-datagram-buffer.mjs", web));
let replaced = false;
const window350 = {name:"repair-window-350",setup(b){
  b.onLoad({filter:/video-datagrams\.mjs$/},async ({path:file}) => {
    const src = await fs.readFile(file,"utf8");
    const marker = "const REPAIR_REASSEMBLY_MS = 200;";
    if (src.split(marker).length !== 2) throw Error("Repair window source changed.");
    replaced = true;
    return {contents:src.replace(marker,"const REPAIR_REASSEMBLY_MS = 350;"),loader:"js",resolveDir:work};
  });
}};
await build({absWorkingDir:work,entryPoints:["relay-moq.mjs"],plugins:[relayDatagramBuffer,window350],
  outfile:output,bundle:true,format:"esm",minify:true,target:"es2022",legalComments:"eof"});
if (!replaced) throw Error("Repair window module was not bundled.");
