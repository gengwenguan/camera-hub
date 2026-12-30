// Experimental wire reader used exclusively by the benchmark bundle.
const H=17, N=983, WIDTH=12, AGE=200, FRAMES=16;
export class XorProbe {
  frames=new Map(); newest=0;
  stats={parities:0,recovered:0,keys:0,laterOriginal:0};
  feed(packet,now) {
    const b=packet.payload;if(b.length<H+1||b.length>H+2+N)return;
    const v=new DataView(b.buffer,b.byteOffset,b.byteLength);
    const id=v.getUint32(0), part=v.getUint16(4), count=v.getUint16(6),flag=b[8],key=flag&1;
    const parity=!!(flag&2),pts=v.getBigUint64(9);
    if(!id||flag>3||count<2||count>267||packet.timestamp.value!==id*65536+part)return;
    const stripes=Math.ceil(count/WIDTH),group=parity?(part^0x8000):part%stripes;
    if(parity ? (group>=stripes||b.length!==H+2+N) :
        (part>=count||b.length>H+N||(part+1<count&&b.length!==H+N)))return;
    this.newest=Math.max(this.newest,id);
    for(const i of this.frames.keys())if(i<=this.newest-FRAMES)this.frames.delete(i);
    if(id<=this.newest-FRAMES)return;
    let f=this.frames.get(id);
    if(!f){f={at:now,count,key,pts,groups:new Map()};this.frames.set(id,f);}
    if(now-f.at>=AGE||count!==f.count||key!==f.key||pts!==f.pts)return;
    let g=f.groups.get(group);
    if(!g){g={parts:0,n:0,len:0,x:new Uint8Array(N),parity:false,done:false};f.groups.set(group,g);}
    if(g.done){
      if(!parity && g.missing===part){this.stats.laterOriginal++;g.missing=-1;}
      return;
    }
    let body;
    if(parity){if(g.parity)return;this.stats.parities++;g.parity=true;g.len^=v.getUint16(H);body=b.subarray(H+2);}
    else{
      const bit=1<<Math.floor(part/stripes);if(g.parts&bit)return;
      g.parts|=bit;g.n++;body=b.subarray(H);g.len^=body.length;
    }
    const total=Math.ceil((count-group)/stripes);
    if(g.n===total){g.done=true;g.x=null;return;}
    for(let i=0;i<body.length;i++)g.x[i]^=body[i];
    if(!g.parity||g.n+1!==total)return;
    let missing=0;while(g.parts&(1<<missing))missing++;
    const idx=group+missing*stripes,len=g.len;
    if(len<1||len>N||(idx+1<count&&len!==N)){g.done=true;g.x=null;return;}
    const payload=new Uint8Array(H+len);payload.set(b.subarray(0,H));
    new DataView(payload.buffer).setUint16(4,idx);payload[8]=key;
    payload.set(g.x.subarray(0,len),H);g.x=null;g.done=true;g.missing=idx;
    this.stats.recovered++;this.stats.keys+=key;
    return {timestamp:{value:id*65536+idx},payload};
  }
}
