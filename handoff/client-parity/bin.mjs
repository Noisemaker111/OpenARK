import {readFileSync} from "node:fs";
for (const f of process.argv.slice(2)) {
  const raw=readFileSync(f); const d=Buffer.from(Bun.zstdDecompressSync(raw.subarray(24)));
  let p=20; const u32=()=>{const v=d.readUInt32LE(p);p+=4;return v}, u8=()=>d[p++], h=()=>{const v=d.subarray(p,p+8).toString("hex");p+=8;return v}, sl=()=>{const n=u32();p+=n;return n};
  u32();u32(); sl(); sl(); sl();
  const tex=()=>({f:u32(),w:u32(),h:u32(),h1:h(),h2:h()});
  const pbr=u32(); for(let i=0;i<pbr;i++){u32();u32(); if(u8()) tex();}
  const tc=u32(); for(let i=0;i<tc;i++){p+=28; sl(); sl();}
  u32(); sl(); sl(); if(u8()) tex(); for(let k=0;k<3;k++) if(u8()) tex();
  const n=u32(); const by={}; const list=[];
  for(let i=0;i<n;i++){const t=tex(); list.push(t); const k=`fmt${t.f} ${t.w}x${t.h}`; by[k]=(by[k]||0)+1;}
  console.log(f.split("/")[0], "pool",n, JSON.stringify(by));
  console.log([...new Set(list.map(t=>`${t.f}:${t.w}:${t.h}:${t.h1}`))].length);
}
{ const {openSync,readSync}=await import("node:fs");
  for (const f of process.argv.slice(2)) {
    const raw=readFileSync(f); const d=Buffer.from(Bun.zstdDecompressSync(raw.subarray(24))); const dir=f.split("/")[0]+"/blobs/";
    let p=20; const u32=()=>{const v=d.readUInt32LE(p);p+=4;return v}, u8=()=>d[p++], h=()=>{const v=d.readBigUInt64LE(p).toString(16).padStart(16,"0");p+=8;return v}, sl=()=>{const n=u32();p+=n;return n};
    u32();u32(); sl(); sl(); sl();
    const tex=()=>({f:u32(),w:u32(),h:u32(),h1:h(),h2:h()});
    const pbr=u32(); for(let i=0;i<pbr;i++){u32();u32(); if(u8()) tex();}
    const tc=u32(); for(let i=0;i<tc;i++){p+=28; sl(); sl();}
    u32(); sl(); sl(); if(u8()) tex(); for(let k=0;k<3;k++) if(u8()) tex();
    const n=u32(); const by={};
    for(let i=0;i<n;i++){const t=tex(); const fs=require("node:fs"); let len="?"; for (const nm of [t.h1+t.h2, t.h2+t.h1, t.h1+"_"+t.h2]) { try { len=fs.readFileSync(dir+nm+".zst").readBigUInt64LE(0).toString(); break; } catch {} } const k=`${t.f}:${t.w}x${t.h}=${len}`; by[k]=(by[k]||0)+1;}
    console.log(JSON.stringify(by));
  }
}
