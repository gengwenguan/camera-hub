import test from "node:test";
import assert from "node:assert/strict";
import {XorProbe} from "./xor-probe.mjs";
function pkt(id,i,n,k,body) {
  const payload=new Uint8Array(17+body.length),v=new DataView(payload.buffer);
  v.setUint32(0,id);v.setUint16(4,i);v.setUint16(6,n);payload[8]=k;v.setBigUint64(9,733n);payload.set(body,17);
  return {timestamp:{value:id*65536+i},payload};
}
function fixture(n,group=0) {
  const data=Array.from({length:n},(_,i)=>pkt(23,i,n,1,Uint8Array.from({length:i===n-1?11:983},(_,k)=>(i*3+k)%239)));
  const stride=Math.ceil(n/12), bytes=new Uint8Array(985);let len=0;
  for(let i=group;i<n;i+=stride){const body=data[i].payload.subarray(17);len^=body.length;for(let k=0;k<body.length;k++)bytes[2+k]^=body[k];}
  new DataView(bytes.buffer).setUint16(0,len);
  return {data,p:pkt(23,0x8000+group,n,3,bytes)};
}
test("recovers one missing original exactly, including a short tail, parity first or last",()=>{
  for(const n of [3,9,24,26])for(let missing=0;missing<n;missing++){
    const {data,p}=fixture(n,missing%Math.ceil(n/12));
    for(const first of [true,false]){
      const x=new XorProbe(),others=data.filter((_,i)=>i!==missing);
      const received=(first?[p,...others]:[...others,p]).map(a=>x.feed(a,1)).filter(Boolean);
      assert.deepEqual(received,[data[missing]]);assert.equal(x.feed(p,3),undefined);
    }
  }
});
test("cannot recover two holes, extend an expired window, or use a conflicting timestamp",()=>{
  const {data,p}=fixture(4);let x=new XorProbe();
  for(const a of [data[0],p,data[2],data[0]])assert.equal(x.feed(a,0),undefined);
  assert.equal(x.feed(data[1],200),undefined);
  x=new XorProbe();x.feed(data[0],0);x.feed(data[1],0);x.feed(data[2],0);
  new DataView(p.payload.buffer).setBigUint64(9,734n);assert.equal(x.feed(p,5),undefined);
});
