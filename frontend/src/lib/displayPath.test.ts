import {describe,expect,it} from 'vitest';
import {displayPath} from './displayPath';

describe('displayPath',()=>{
  it.each([
    [String.raw`\\?\D:\project`,String.raw`D:\project`],
    [String.raw`\\?\UNC\server\share\project`,String.raw`\\server\share\project`],
    [String.raw`\\?\d:\工作目录`,String.raw`d:\工作目录`],
  ])('displays %s as %s',(raw,expected)=>expect(displayPath(raw)).toBe(expected));
  it.each([
    '/Users/dot/project',String.raw`D:\project`,
    String.raw`\\server\share`,String.raw`\\?\Volume{abc}\project`,
    String.raw`\\?\GLOBALROOT\Device\HarddiskVolume1`,
    String.raw`\\?\D:\project.`,String.raw`\\?\D:\CON.txt`,
    String.raw`\\?\D:\path\..\other`,String.raw`\\?\D:\name:stream`,
  ])('retains paths requiring their original spelling: %s',raw=>expect(displayPath(raw)).toBe(raw));
});
