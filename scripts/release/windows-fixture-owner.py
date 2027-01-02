"""Build a normal owner-private *disposable* Windows profile on elevated CI.
Only the fixture process's default token owner is temporarily set to its own
user SID. Product ACL checks remain strict; no real user profile is changed.
"""
from contextlib import contextmanager
import ctypes
import base64
from ctypes import wintypes
import os
from pathlib import Path
import subprocess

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

def protect_fixture(path,sid):
    path=Path(path)
    if not path.is_dir() or path.is_symlink() or not path.name.startswith("agentlink-profile-"):
        raise ValueError("only a newly allocated isolated fixture may be protected")
    # Replace the entire DACL of this newly-created fixture, not just its
    # inherited ACEs. Hosted/temp roots may contain explicit additional ACEs.
    script = """
$ErrorActionPreference='Stop'
$p='PATH_VALUE'
$sid=New-Object Security.Principal.SecurityIdentifier('SID_VALUE')
$acl=New-Object Security.AccessControl.DirectorySecurity
$acl.SetOwner($sid)
$acl.SetAccessRuleProtection($true,$false)
$rule=New-Object Security.AccessControl.FileSystemAccessRule($sid,'FullControl','ContainerInherit,ObjectInherit','None','Allow')
$acl.SetAccessRule($rule)
Set-Acl -LiteralPath $p -AclObject $acl
$actual=Get-Acl -LiteralPath $p
$rules=@($actual.GetAccessRules($true,$true,[Security.Principal.SecurityIdentifier]))
if (!$actual.AreAccessRulesProtected -or $rules.Count -ne 1 -or $rules[0].IdentityReference.Value -ne $sid.Value) {throw 'fixture ACL did not become owner-private'}
""".replace("PATH_VALUE",str(path).replace("'","''")).replace("SID_VALUE",sid)
    subprocess.run(["powershell.exe","-NoProfile","-NonInteractive","-EncodedCommand",
                    base64.b64encode(script.encode("utf-16le")).decode("ascii")],
                   check=True,stdout=subprocess.DEVNULL)


def model_localappdata_inheritance(root, local):
    """Model standard shared/read-only ancestor ACEs in the disposable tree."""
    root, local = Path(root).resolve(), Path(local).resolve()
    if not root.name.startswith("agentlink-profile-") or local != root / "Home" / "AppData" / "Local":
        raise ValueError("only the isolated LocalAppData fixture may be changed")
    script = """
$ErrorActionPreference='Stop'
$p='PATH_VALUE'
$acl=Get-Acl -LiteralPath $p
$users=[Security.Principal.SecurityIdentifier]::new('S-1-5-32-545')
$rule=[Security.AccessControl.FileSystemAccessRule]::new($users,'ReadAndExecute','ContainerInherit,ObjectInherit','None','Allow')
$acl.AddAccessRule($rule)
Set-Acl -LiteralPath $p -AclObject $acl
""".replace("PATH_VALUE",str(local).replace("'","''"))
    subprocess.run(["powershell.exe","-NoProfile","-NonInteractive","-EncodedCommand",
                    base64.b64encode(script.encode("utf-16le")).decode("ascii")],
                   check=True,stdout=subprocess.DEVNULL)
