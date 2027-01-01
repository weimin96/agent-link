/** UI shape check only; target authority independently validates all addresses. */
export function parseBrowserDocumentUrl(value:string):URL|null{
  try{
    const url=new URL(value);
    const targetLoopback=url.protocol==='http:'&&url.hostname==='127.0.0.1'&&!!url.port
      &&/^http:\/\/127\.0\.0\.1:[1-9][0-9]{0,4}\//.test(value);
    return (url.protocol==='https:'||targetLoopback)&&!url.username&&!url.password
      &&!url.search&&!url.hash&&value.length<=2048?url:null;
  }catch{return null;}
}
