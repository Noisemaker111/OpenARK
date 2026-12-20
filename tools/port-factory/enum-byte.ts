// MSVC can fold enum wrapper operators into one symbol. Ghidra prints the
// canonical template with an underscore and reconstructs EDX from its lanes.
const operator=/^TEnumAsByte<enum_(\w+)>::operator(==|!=)$/;

export function sameSourceName(indexed:string,native:string) {
  if (indexed===native) return true;
  const match=operator.exec(native);
  return !!match && indexed===`TEnumAsByte<enum ${match[1]}>::operator${match[2]}`;
}

export function lowerEnumByteComparison(name:string,signature:string,tag:string,body:string) {
  const match=operator.exec(name);
  if (!match || !/^[a-f0-9]+_[1-9]\d*$/.test(tag)) return;
  const [,enumeration,op]=match;
  if (signature!==`bool operator${op}(void * this, ${enumeration} param_1)`) return;
  const bodyPattern=/^undefined3 (\w+); return \(uint\)\*\(byte \*\)this (==|!=) CONCAT31\(\1,param_1\);$/;
  if (bodyPattern.exec(body.trim().replace(/\s+/g," "))?.[2]!==op) return;
  const symbol=`port_${tag}`;
  return {symbol,rust:`#[unsafe(no_mangle)]
pub unsafe extern "C" fn ${symbol}(storage: *const u8, value: u32) -> bool {
    u32::from(unsafe { storage.read() }) ${op} value
}
`};
}
