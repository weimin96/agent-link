/** Input validation only: native checks the code, target ID and authenticated identity. */
export function isLongTermReaderCode(value:string):boolean{
  const code=value.trim();
  if(/^DB1-[a-f0-9]{32}$/i.test(code))return true;
  return /^DB2-[A-Za-z0-9_-]{6,48}$/.test(code)&&/[a-z]/i.test(code.slice(4))&&/\d/.test(code.slice(4));
}
