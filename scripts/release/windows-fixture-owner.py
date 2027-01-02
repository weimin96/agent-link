"""Build a normal owner-private *disposable* Windows profile on elevated CI.
Only the fixture process's default token owner is temporarily set to its own
user SID. Product ACL checks remain strict; no real user profile is changed.
"""
from contextlib import contextmanager
import ctypes
from ctypes import wintypes
import os
from pathlib import Path
import struct
import tempfile

@contextmanager
def fixture_owner():
    if os.name != "nt":
        raise RuntimeError("native Windows fixture only")
    advapi=ctypes.WinDLL("advapi32",use_last_error=True)
    kernel=ctypes.WinDLL("kernel32",use_last_error=True)
    kernel.GetCurrentProcess.restype=wintypes.HANDLE
    kernel.CloseHandle.argtypes=[wintypes.HANDLE];kernel.CloseHandle.restype=wintypes.BOOL
    kernel.LocalFree.argtypes=[wintypes.HLOCAL];kernel.LocalFree.restype=wintypes.HLOCAL
    advapi.OpenProcessToken.argtypes=[wintypes.HANDLE,wintypes.DWORD,ctypes.POINTER(wintypes.HANDLE)]
    advapi.OpenProcessToken.restype=wintypes.BOOL
    advapi.GetTokenInformation.argtypes=[wintypes.HANDLE,ctypes.c_int,ctypes.c_void_p,wintypes.DWORD,ctypes.POINTER(wintypes.DWORD)]
    advapi.GetTokenInformation.restype=wintypes.BOOL
    advapi.SetTokenInformation.argtypes=[wintypes.HANDLE,ctypes.c_int,ctypes.c_void_p,wintypes.DWORD]
    advapi.SetTokenInformation.restype=wintypes.BOOL
    advapi.ConvertSidToStringSidW.argtypes=[ctypes.c_void_p,ctypes.POINTER(wintypes.LPWSTR)]
    advapi.ConvertSidToStringSidW.restype=wintypes.BOOL
    token=wintypes.HANDLE()
    if not advapi.OpenProcessToken(kernel.GetCurrentProcess(),0x0008|0x0080,ctypes.byref(token)):
        raise ctypes.WinError(ctypes.get_last_error())
    def query(kind):
        size=wintypes.DWORD()
        advapi.GetTokenInformation(token,kind,None,0,ctypes.byref(size))
        if not size.value:raise ctypes.WinError(ctypes.get_last_error())
        buf=ctypes.create_string_buffer(size.value)
        if not advapi.GetTokenInformation(token,kind,buf,size,ctypes.byref(size)):
            raise ctypes.WinError(ctypes.get_last_error())
        sid=ctypes.cast(buf,ctypes.POINTER(ctypes.c_void_p)).contents.value
        if not sid:raise RuntimeError("missing token SID")
        return buf,sid
    def set_owner(sid):
        value=ctypes.c_void_p(sid)
        if not advapi.SetTokenInformation(token,4,ctypes.byref(value),ctypes.sizeof(value)):
            raise ctypes.WinError(ctypes.get_last_error())
    try:
        user_storage,user_sid=query(1)
        owner_storage,prior_owner=query(4)
        # Keep both backing buffers alive while their SID pointers are used.
        sid_text=wintypes.LPWSTR()
        if not advapi.ConvertSidToStringSidW(user_sid,ctypes.byref(sid_text)):
            raise ctypes.WinError(ctypes.get_last_error())
        try: sid=str(sid_text.value)
        finally: kernel.LocalFree(ctypes.cast(sid_text,wintypes.HLOCAL))
        set_owner(user_sid)
        try: yield sid
        finally: set_owner(prior_owner)
    finally: kernel.CloseHandle(token)

def _fixture_directory(path):
    path=Path(path)
    if not path.is_dir() or path.is_symlink() or path.lstat().st_file_attributes & 0x400:
        raise ValueError("only a real disposable directory may be protected")
    if any(path.iterdir()):
        raise ValueError("fixture ACL must be set before adding contents")
    return path.resolve()


def _set_fixture_acl(path, sid, extra_read=False):
    """Use native Win32 directly, independent of PowerShell module paths."""
    advapi=ctypes.WinDLL("advapi32",use_last_error=True)
    kernel=ctypes.WinDLL("kernel32",use_last_error=True)
    ptr=ctypes.c_void_p
    pptr=ctypes.POINTER(ptr)
    dword=wintypes.DWORD
    kernel.LocalFree.argtypes=[wintypes.HLOCAL]
    kernel.LocalFree.restype=wintypes.HLOCAL
    advapi.ConvertStringSecurityDescriptorToSecurityDescriptorW.argtypes=[wintypes.LPCWSTR,dword,pptr,ctypes.POINTER(dword)]
    advapi.ConvertStringSecurityDescriptorToSecurityDescriptorW.restype=wintypes.BOOL
    advapi.GetSecurityDescriptorOwner.argtypes=[ptr,pptr,ctypes.POINTER(wintypes.BOOL)]
    advapi.GetSecurityDescriptorOwner.restype=wintypes.BOOL
    advapi.GetSecurityDescriptorDacl.argtypes=[ptr,ctypes.POINTER(wintypes.BOOL),pptr,ctypes.POINTER(wintypes.BOOL)]
    advapi.GetSecurityDescriptorDacl.restype=wintypes.BOOL
    advapi.GetSecurityDescriptorControl.argtypes=[ptr,ctypes.POINTER(wintypes.WORD),ctypes.POINTER(dword)]
    advapi.GetSecurityDescriptorControl.restype=wintypes.BOOL
    advapi.SetNamedSecurityInfoW.argtypes=[wintypes.LPWSTR,dword,dword,ptr,ptr,ptr,ptr]
    advapi.SetNamedSecurityInfoW.restype=dword
    advapi.GetNamedSecurityInfoW.argtypes=[wintypes.LPCWSTR,dword,dword,pptr,pptr,pptr,pptr,pptr]
    advapi.GetNamedSecurityInfoW.restype=dword
    advapi.EqualSid.argtypes=[ptr,ptr]
    advapi.EqualSid.restype=wintypes.BOOL

    def check(ok):
        if not ok:
            raise ctypes.WinError(ctypes.get_last_error())

    def ace_bytes(acl):
        header=ctypes.string_at(acl,8)
        _,_,limit,count,_=struct.unpack("<BBHHH",header)
        raw=ctypes.string_at(acl,limit)
        records=[]
        offset=8
        for _ in range(count):
            if offset+4>limit:
                raise RuntimeError("malformed fixture ACL")
            size=struct.unpack_from("<H",raw,offset+2)[0]
            if size<4 or offset+size>limit:
                raise RuntimeError("malformed fixture ACE")
            records.append(raw[offset:offset+size])
            offset+=size
        return sorted(records)

    # Explicit protected owner-only DACL. The only intentionally broader
    # directory is the empty synthetic LocalAppData, to model inherited RX.
    sddl=f"O:{sid}D:P(A;OICI;FA;;;{sid})"
    if extra_read:
        sddl+="(A;OICI;0x1200a9;;;BU)"
    expected=ptr()
    actual=ptr()
    check(advapi.ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl,1,ctypes.byref(expected),None))
    try:
        owner=ptr()
        acl=ptr()
        present=wintypes.BOOL()
        defaulted=wintypes.BOOL()
        check(advapi.GetSecurityDescriptorOwner(expected,ctypes.byref(owner),ctypes.byref(defaulted)))
        check(advapi.GetSecurityDescriptorDacl(expected,ctypes.byref(present),ctypes.byref(acl),ctypes.byref(defaulted)))
        if not owner.value or not present.value or not acl.value:
            raise RuntimeError("fixture descriptor lacks owner or DACL")
        # SE_FILE_OBJECT, OWNER/DACL_SECURITY_INFORMATION, PROTECTED_DACL.
        status=advapi.SetNamedSecurityInfoW(str(path),1,0x80000005,owner,None,acl,None)
        if status:
            raise ctypes.WinError(status)
        observed_owner=ptr()
        observed_acl=ptr()
        status=advapi.GetNamedSecurityInfoW(str(path),1,5,ctypes.byref(observed_owner),None,ctypes.byref(observed_acl),None,ctypes.byref(actual))
        if status:
            raise ctypes.WinError(status)
        control=wintypes.WORD()
        revision=dword()
        check(advapi.GetSecurityDescriptorControl(actual,ctypes.byref(control),ctypes.byref(revision)))
        if not observed_owner.value or not observed_acl.value or not advapi.EqualSid(owner,observed_owner) or not control.value & 0x1000 or ace_bytes(acl)!=ace_bytes(observed_acl):
            raise RuntimeError("fixture ACL did not exactly match its intended protected rules")
    finally:
        if actual.value:
            kernel.LocalFree(actual)
        kernel.LocalFree(expected)


def protect_fixture(path,sid):
    path=_fixture_directory(path)
    if not path.name.startswith("agentlink-profile-"):
        raise ValueError("only a newly allocated isolated fixture may be protected")
    _set_fixture_acl(path,sid)


def model_localappdata_inheritance(root,local,sid):
    """Model standard shared/read-only ancestor ACEs in the disposable tree."""
    root=Path(root).resolve()
    local=_fixture_directory(local)
    if not root.name.startswith("agentlink-profile-") or local != root / "Home" / "AppData" / "Local":
        raise ValueError("only the isolated LocalAppData fixture may be changed")
    _set_fixture_acl(local,sid,extra_read=True)


if __name__ == "__main__":
    # Exercise the very same token, path and ACL operations before any build.
    with fixture_owner() as sid, tempfile.TemporaryDirectory(prefix="agentlink-profile-") as tmp:
        root=Path(tmp)
        protect_fixture(root,sid)
        local=root/"Home"/"AppData"/"Local"
        local.mkdir(parents=True)
        model_localappdata_inheritance(root,local,sid)
        print("PASS native Windows fixture owner and inherited ACL preflight")
