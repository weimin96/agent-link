// Windows canonicalize() returns verbatim paths. Render ordinary drive/UNC
// paths without the prefix, but retain paths whose meaning depends on it.
export function displayPath(path:string):string {
  const prefix='\\\\?\\';
  if(!path.startsWith(prefix))return path;
  const tail=path.slice(prefix.length);
  let ordinary:string;
  let parts:string[];
  if(/^[a-z]:\\/i.test(tail)){
    ordinary=tail;
    parts=tail.slice(3).split('\\');
  }else if(/^UNC\\[^\\]+\\[^\\]+(?:\\|$)/i.test(tail)){
    ordinary='\\\\'+tail.slice(4);
    parts=tail.slice(4).split('\\');
  }else return path;
  // Never disguise device paths, dot segments, trailing dots/spaces,
  // alternate stream syntax or names requiring verbatim semantics.
  if(parts.some(part=>part!==''&&(
    /[. ]$/.test(part)||/[<>:"/|?*]/.test(part)||[...part].some(c=>c.charCodeAt(0)<32)||
    /^(?:CON|PRN|AUX|NUL|COM[0-9¹²³]|LPT[0-9¹²³])(?:\.|$)/i.test(part)
  )))return path;
  return ordinary;
}
