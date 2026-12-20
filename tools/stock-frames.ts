// The recorder uses the same monotonic clock for socket reads and GameMode
// ticks. InPacketId is the UE receive watermark, independent of outgoing ACKs.
const header="frame\tworld\tconnection\tinPacket\toutPacket\tticks\tqueuedBytes\telapsedNs";
type Frame={frame:number;world:number;connection:string;input:number;output:number;ticks:number;queuedBytes:number;ns:number};

export function stockFrames(text:string) {
  const [first,...lines]=text.trimEnd().split(/\r?\n/);
  if (first!==header || !lines.length) throw Error("Missing stock frame timeline");
  const frames:Frame[]=[];
  for (const line of lines) {
    const fields=line.split("\t");
    const connection=fields[2];
    const [frame,world,,input,output,ticks,queuedBytes,ns]=fields.map(Number);
    if (fields.length!==8 || fields.some(x=>!x.trim()) || !/^[1-9]\d*$/.test(connection) ||
        BigInt(connection)>0xffffffffffffffffn || !Number.isFinite(world) ||
        ![frame,input,output,ticks,queuedBytes,ns].every(Number.isSafeInteger) ||
        frame<0 || input< -1 || output<0 || ns<0 || queuedBytes< -2147483648 || queuedBytes>2147483647)
      throw Error("Invalid stock frame");
    const prev=frames.at(-1);
    if (prev && (prev.connection!==connection || frame!==prev.frame+1 || world<prev.world ||
        ns<=prev.ns || input<prev.input || output<prev.output || ticks<prev.ticks))
      throw Error("Discontinuous stock frame timeline at "+frame);
    frames.push({frame,world,connection,input,output,ticks,queuedBytes,ns});
  }
  return frames;
}

// Never use outgoing packets or reply timestamps to choose the pass. Keep
// any post-disconnect tail in the comparison as individual unverified inputs.
export function frameSchedule(frames:Frame[],packets:{id:number}[],requests:{ms:number}[],firstMs:number,rows:string[]) {
  let i=0;
  const assigned=packets.map(({id},j)=>{
    while (i<frames.length && frames[i].input<id) i++;
    const f=frames[i];
    const arrival=firstMs+requests[j].ms-1;
    if (i===0 || f && Math.floor(f.ns/1e6)<arrival)
      throw Error("Unbracketed stock movement packet "+id);
    if (!f && arrival<Math.floor(frames.at(-1)!.ns/1e6))
      throw Error("Stock movement timeline ended before packet "+id+" was processed");
    return f;
  });
  if (!assigned[0]) throw Error("No measured movement frames");
  const passes=assigned.map((f,j)=>({
    frame:f?.frame ?? null,
    queuedBytes:f?.queuedBytes,
    ms:f ? Math.floor(f.ns/1e6)-firstMs+1 : requests[j].ms,
    defer:!!f && f===assigned[j+1],
  }));
  const scheduled=[rows[0],...passes.map(({ms,defer},j)=>{
    const row=rows[j+1];
    // Supply the recorded connection balance only at the end of a
    // measured batch. The production sender still decides readiness.
    return row+(defer?" defer "+ms:assigned[j]?" dispatch "+ms+" credit "+assigned[j].queuedBytes:"");
  })];
  const unmeasured=passes.filter(p=>p.frame===null).length;
  return {rows:scheduled.join("\n"),passes,unmeasured,
    batches:passes.filter(p=>!p.defer).length-unmeasured,first:assigned[0].frame,last:frames.at(-1)!.frame};
}
