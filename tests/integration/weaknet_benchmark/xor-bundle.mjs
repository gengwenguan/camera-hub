import fs from "node:fs/promises";
import path from "node:path";
import {fileURLToPath} from "node:url";
const [out,fault]=process.argv.slice(2),web=new URL("../../../web-src/",import.meta.url),work=fileURLToPath(web);
if(fault && fault!=="--one-erasure")throw Error("Unknown fault control");
if(!out||path.resolve(out).startsWith(path.dirname(path.resolve(work))+path.sep))throw Error("Specify a test bundle output outside the checkout");
const {build}=await import(new URL("node_modules/esbuild/lib/main.js",web));
const {relayDatagramBuffer}=await import(new URL("relay-datagram-buffer.mjs",web));
const codec=await fs.readFile(new URL("xor-probe.mjs",import.meta.url),"utf8");
const probe={name:"test-xor-stripes",setup(b){b.onLoad({filter:/video-datagrams\.mjs$/},async({path:file})=>{
  const original=await fs.readFile(file,"utf8"),marker="  push(packet, now) {";
  if(original.split(marker).length!==2)throw Error("Unexpected receiver source");
  return {contents:codec+"\n"+original.replace(marker,`  xor=new XorProbe();
  push(packet,now) {
    if (packet.payload.length<17) return;
    ${fault?`const h=new DataView(packet.payload.buffer,packet.payload.byteOffset,17);
    if (h.getUint8(8)<2 && h.getUint32(0)%10===7 && h.getUint16(4)===1) {
      globalThis.xorInjectedErasures=(globalThis.xorInjectedErasures||0)+1; return;
    }`:""}
    const recovered=this.xor.feed(packet,now);
    globalThis.cdnXorStats=this.xor.stats;
    if ((packet.payload[8]&2)===0) this.pushOriginal(packet,now);
    if (recovered) this.pushOriginal(recovered,now);
  }
  pushOriginal(packet, now) {`),loader:"js",resolveDir:work};
});}};
await build({absWorkingDir:work,entryPoints:["relay-moq.mjs"],plugins:[relayDatagramBuffer,probe],
  outfile:path.resolve(out),bundle:true,format:"esm",minify:true,target:"es2022",legalComments:"eof"});
