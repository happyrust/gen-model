"""Read-only smoke test for the history-serve process, using a fresh working directory."""
from __future__ import annotations

import argparse
import http.client
import json
import os
from pathlib import Path
import subprocess
import tempfile
import threading
import time
import urllib.parse

def run(args):
    exe, runtime, archive = args.exe.resolve(strict=True), args.runtime.resolve(strict=True), args.root.resolve(strict=True)
    env = {k: os.environ[k] for k in ("SystemRoot","SYSTEMROOT","TEMP","TMP","TMPDIR","HOME","USERPROFILE","PATH","LANG") if k in os.environ}
    env["AIOS_DUCKDB_DIR"] = str(runtime)
    with tempfile.TemporaryDirectory(prefix="history-read-") as cwd:
        process = subprocess.Popen([str(exe),"history-serve","--root",str(archive),"--port","0"], env=env, cwd=cwd, stdin=subprocess.DEVNULL,stdout=subprocess.PIPE,stderr=subprocess.STDOUT)
        try:
            ready = threading.Event()
            lines, ports = [], []
            def pump():
                for b in process.stdout:
                    line = b.decode("utf-8",errors="replace").strip()
                    lines.append(line)
                    if "历史只读服务已就绪" in line:
                        ports.append(int(line.split()[-1]))
                        ready.set()
                ready.set()
            thread=threading.Thread(target=pump,daemon=True)
            thread.start()
            if not ready.wait(40) or not ports:
                raise RuntimeError("历史服务启动失败 " + str(lines[-2:]))
            def get(name,query=None,expected=200):
                c=http.client.HTTPConnection("localhost",ports[0],timeout=180)
                try:
                    route="/api/v1/"+name
                    if query: route+="?"+urllib.parse.urlencode(query)
                    c.request("GET",route)
                    r=c.getresponse()
                    payload=r.read()
                    if r.status!=expected:raise RuntimeError(f"{name} HTTP {r.status} {payload[:300]}")
                    return json.loads(payload)
                finally:c.close()
            catalog=get("history-archive/catalog")
            if not catalog["offline"]:raise ValueError("未启用只读模式")
            g=next(g for g in catalog["generations"] if g["dbnum"]==args.dbnum and (g["generation"]==args.generation if args.generation else g["current"]))
            p=dict(history_source="archive",generation=g["generation"],dbnum=args.dbnum,archive_dbnum=args.dbnum,archive_revision=g["revision"],refno=args.refno,scope="subtree",include_attributes="true")
            get("node/versions",dict(p,archive_revision="stale"),409)
            vs=[]
            while True:
                table=get("node/versions",p)
                if table["file_latest_sesno"]!=g["last_sesno"]:raise ValueError("归档水位不一致")
                for v in table["versions"]:
                    if vs and v["sesno"]<=vs[-1]["sesno"]:raise ValueError("分页顺序异常")
                    vs.append(v)
                if not table["truncated"]:break
                if not table["versions"]:raise ValueError("分页为空")
                p["since_sesno"]=vs[-1]["sesno"]
            if not vs:raise RuntimeError("该节点没有可验收的保存")
            p.pop("since_sesno",None)
            if args.reference:
                obj=json.loads(args.reference.read_bytes())
                if obj["dbnum"]!=args.dbnum or obj["refno"].replace("/","_")!=args.refno.replace("/","_") or obj["truncated"]:
                    raise ValueError("对照范围错误")
                def normalize(x):
                    return (x["sesno"],x["session_time"],x["impact"],x["units_changed"],x["changed_nodes"],x["metadata_nodes"],sorted((v["refno"],v["kind"],v["noun"],v.get("name") or "",sorted(v.get("attributes",[]))) for v in x["change_keys"]))
                expected=[normalize(x) for x in obj["versions"] if x["sesno"]<=g["last_sesno"]]
                if [normalize(x) for x in vs]!=expected:raise ValueError("与原始版本列表不同")
            sample=[]
            for at in sorted(set([vs[0]["sesno"],vs[-1]["sesno"]])):
                tree=get("node/history-tree",dict(p,sesno=at,revision=g["revision"],limit=4096))
                manifest=get("node/history-manifest",dict(p,sesno=at,revision=g["revision"],limit=1000))
                if tree["sesno"]!=at or manifest["revision"]!=tree["revision"] or not manifest["complete"]:
                    raise ValueError("树和清单修订号不匹配")
                sample.append(dict(sesno=at,previous=tree["previous"],nodes=tree["total"],units=manifest["total"]))
            print(json.dumps(dict(generation=g["generation"],sessions=g["sessions"],last=g["last_sesno"],versions=len(vs),changes=sum(x["changed_nodes"] for x in vs),frames=sample),ensure_ascii=False))
        finally:
            if process.poll() is None:
                process.terminate()
                try: process.wait(timeout=8)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait()
if __name__=="__main__":
    parser=argparse.ArgumentParser(description=__doc__)
    for key in ["exe","root","runtime"]:parser.add_argument("--"+key,type=Path,required=True)
    parser.add_argument("--dbnum",type=int,required=True)
    parser.add_argument("--refno",required=True)
    parser.add_argument("--generation")
    parser.add_argument("--reference",type=Path)
    run(parser.parse_args())
