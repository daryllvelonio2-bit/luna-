#!/bin/sh
# Build Luna natively for the Shiina aarch64 / Alpine / musl sandbox.
# This script is for env/shiina-aarch64-alpine-musl ONLY (see
# docs/ENV_SHIINA_AARCH64_ALPINE_MUSL.md). CI artifacts are x86_64/glibc
# and cannot execute here, so this device must build from source.
set -eu
cd "$(dirname "$0")/.."

if [ "$(uname -m)" != "aarch64" ]; then
  echo "error: this build script is for aarch64 only (got $(uname -m))" >&2
  exit 1
fi
if [ ! -e /lib/libc.musl-aarch64.so.1 ]; then
  echo "error: musl libc not found; expected Alpine aarch64" >&2
  exit 1
fi

# Toolchain: Alpine packages rust cargo clang lld pkgconf build-base
# (apk add --no-cache rust cargo clang lld pkgconf build-base alsa-lib-dev)
# Alpine's gcc/ar symlinks in /usr/bin are mangled by the sandbox overlay,
# while /usr/aarch64-alpine-linux-musl/bin/{ar,ranlib,...} are real files
# and clang works natively. Prefer those explicitly.
export CC="${CC:-clang}"
export CXX="${CXX:-clang++}"
if [ -x /usr/aarch64-alpine-linux-musl/bin/ar ]; then
  export AR="${AR:-/usr/aarch64-alpine-linux-musl/bin/ar}"
  export RANLIB="${RANLIB:-/usr/aarch64-alpine-linux-musl/bin/ranlib}"
fi
export CARGO_INCREMENTAL=0
# Phone sandbox: keep parallel jobs modest to bound memory.
# 2 jobs: the phone sandbox has ~7.7G RAM; limit parallelism (upstream
# codegen-units=256 kept so incremental artifacts stay reusable).
export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}"

# rust-embed needs web/dist at compile time; CI builds the real frontend
# with npm first. For a local CLI-only check a placeholder is enough
# (web/dist/ is gitignored); build the frontend for a real web UI.
if [ ! -f web/dist/index.html ]; then
  mkdir -p web/dist
  printf '<!doctype html><title>luna</title>placeholder\n' > web/dist/index.html
  echo "note: web/dist/index.html was absent; wrote a placeholder (gitignored)."
fi


# rquickjs-sys ships bindings per-target but not for Alpine's triple.
# aarch64-unknown-linux-musl bindings are byte-identical to the gnu ones and
# correct here (same arch, musl libc, same C types), so vendor them locally.
for d in "$HOME"/.cargo/registry/src/*/rquickjs-sys-*/src/bindings; do
  if [ -d "$d" ] && [ ! -f "$d/aarch64-alpine-linux-musl.rs" ] && [ -f "$d/aarch64-unknown-linux-musl.rs" ]; then
    cp "$d/aarch64-unknown-linux-musl.rs" "$d/aarch64-alpine-linux-musl.rs"
    echo "vendored rquickjs Alpine bindings in $d"
  fi
done

# Shiina sandbox overlay mangles hardlinks (link(2) -> broken symlinks), which
# breaks cargo build-scripts (e.g. `build-script-build: No such file`).
# A tiny LD_PRELOAD shim turns link/linkat into copies (keeping +x).
SHIM_DIR="${TMPDIR:-/tmp/opencode}"
mkdir -p "$SHIM_DIR"
if [ ! -x "$SHIM_DIR/linkcopy.so" ]; then
  cat > "$SHIM_DIR/linkcopy.c" <<'CEOF'
#define _GNU_SOURCE
#include <fcntl.h>
#include <unistd.h>
#include <sys/stat.h>
#include <errno.h>
#include <string.h>
#include <stdio.h>
#include <limits.h>
static int copy_file(const char *src, const char *dst){
  int in=open(src,O_RDONLY); if(in<0) return -1;
  struct stat st; if(fstat(in,&st)<0){close(in);return -1;}
  int out=open(dst,O_WRONLY|O_CREAT|O_TRUNC,(st.st_mode&0777)|0111);
  if(out<0){close(in);return -1;}
  char buf[65536]; ssize_t n;
  while((n=read(in,buf,sizeof buf))>0){ ssize_t off=0; while(off<n){ ssize_t w=write(out,buf+off,n-off); if(w<0){close(in);close(out);return -1;} off+=w; } }
  if(n<0){close(in);close(out);return -1;}
  fchmod(out,(st.st_mode&07777)|0111); chmod(dst,(st.st_mode&0777)|0111);
  close(in); close(out); return 0;
}
static int resolve(int dirfd, const char *path, char *out, size_t sz){
  if(path==NULL || path[0]=='/' || dirfd==AT_FDCWD){ strncpy(out,path?path:"",sz-1); out[sz-1]=0; return 0; }
  char linkpath[64]; snprintf(linkpath,sizeof linkpath,"/proc/self/fd/%d",dirfd);
  char base[PATH_MAX]; ssize_t r=readlink(linkpath,base,sizeof base-1);
  if(r<0) return -1; base[r]=0; snprintf(out,sz,"%s/%s",base,path); return 0;
}
int link(const char *oldpath, const char *newpath){
  if(access(newpath,F_OK)==0){ errno=EEXIST; return -1; }
  return copy_file(oldpath,newpath);
}
int linkat(int olddirfd, const char *oldpath, int newdirfd, const char *newpath, int flags){
  if(flags){ errno=EPERM; return -1; }
  char src[PATH_MAX], dst[PATH_MAX];
  if(resolve(olddirfd,oldpath,src,sizeof src)<0) return -1;
  if(resolve(newdirfd,newpath,dst,sizeof dst)<0) return -1;
  if(access(dst,F_OK)==0){ errno=EEXIST; return -1; }
  return copy_file(src,dst);
}
CEOF
  clang -shared -fPIC -O2 -o "$SHIM_DIR/linkcopy.so" "$SHIM_DIR/linkcopy.c" -ldl
fi
export LD_PRELOAD="$SHIM_DIR/linkcopy.so${LD_PRELOAD:+:$LD_PRELOAD}"

cargo build --release --bin luna "$@"

BIN="target/release/luna"
# The sandbox overlay sometimes drops the hardlink at target/release/luna
# while the real binary remains under deps/; fall back to it.
if [ ! -x "$BIN" ]; then
  BIN=$(ls -t target/release/deps/luna-* 2>/dev/null | grep -v '\.d$' | head -1 || true)
fi
test -n "$BIN" && test -x "$BIN"

"$BIN" --version

INSTALL_DIR="${INSTALL_DIR:-$HOME/.local/bin}"
mkdir -p "$INSTALL_DIR"
cp "$BIN" "$INSTALL_DIR/luna.new"
chmod +x "$INSTALL_DIR/luna.new"
mv "$INSTALL_DIR/luna.new" "$INSTALL_DIR/luna"
echo "installed $INSTALL_DIR/luna"
"$INSTALL_DIR/luna" --version
