#!/usr/bin/env python3
"""Fail before expensive native builds if the selected release lacks curated notes."""
import re
import sys
from pathlib import Path

def section(text, version):
    headings=list(re.finditer(r"^## \[([^\]\r\n]+)\][ \t]*$",text,re.M))
    matches=[i for i,h in enumerate(headings) if h.group(1)==version]
    if len(matches)!=1:
        raise ValueError(f"CHANGELOG.md needs exactly one section for {version}")
    i=matches[0]
    body=text[headings[i].end():headings[i+1].start() if i+1<len(headings) else len(text)].strip()
    categories=list(re.finditer(r"^### (新增特性|功能改进|问题修复|构建与维护)[ \t]*$",body,re.M))
    if not categories or len({c.group(1) for c in categories})!=len(categories) or not any(re.search(r"^- \S",body[c.end():categories[j+1].start() if j+1<len(categories) else len(body)],re.M) for j,c in enumerate(categories)):
        raise ValueError("release notes require categorized, nonempty changes")
    if len(body)>3500:
        raise ValueError("release notes exceed desktop display budget")
    return body

if __name__=="__main__":
    if len(sys.argv)!=2 or not re.fullmatch(r"(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)",sys.argv[1]):
        raise SystemExit("usage: check-changelog.py X.Y.Z")
    section((Path(__file__).resolve().parents[2]/"CHANGELOG.md").read_text(encoding="utf-8"),sys.argv[1])
    print("Verified curated release notes:",sys.argv[1])
