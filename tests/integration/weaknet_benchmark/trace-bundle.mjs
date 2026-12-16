// Build a test-only module outside web/. Records headers and times, never payload bytes.
import fs from "node:fs/promises";
import path from "node:path";
import {fileURLToPath} from "node:url";
const [stage,out]=process.argv.slice(2);
if (!out || !["ingress","eligible"].includes(stage))
  throw Error("Usage: node trace-bundle.mjs ingress|eligible /outside/checkout/trace.js");
const web=new URL("../../../web-src/",import.meta.url);
const work=fileURLToPath(web), output=path.resolve(out);
const checkout=path.dirname(path.resolve(work));
if(output===checkout || output.startsWith(checkout+path.sep))throw Error("Write the diagnostic build outside the checkout.");
const {build}=await import(new URL("node_modules/esbuild/lib/main.js",web));
const {relayDatagramBuffer}=await import(new URL("relay-datagram-buffer.mjs",web));
const observe={name:"fragment-headers",setup(b){
  b.onLoad({filter:/video-datagrams\.mjs$/},async ({path:file})=>{
    const src=await fs.readFile(file,"utf8"), ingress=stage==="ingress";
    const marker=ingress?"    if (id <= this.retired || index >= count":"    this.newest = Math.max(this.newest, id);";
    if(src.split(marker).length!==2)throw Error("Reassembly changed; check header capture position.");
    const fields=ingress?"now,id,index,count,flag,pts,Number(id <= this.retired)":"now,id,index,count,flag,pts";
    return {contents:src.replace(marker,"    globalThis.benchFragments?.push(["+fields+"]);\n"+marker),loader:"js",resolveDir:work};
  });
}};
await build({absWorkingDir:work,entryPoints:["relay-moq.mjs"],plugins:[relayDatagramBuffer,observe],
  outfile:output,bundle:true,format:"esm",minify:true,target:"es2022",legalComments:"eof"});
