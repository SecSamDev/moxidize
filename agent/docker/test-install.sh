#!/usr/bin/env bash
# Installs the musl agent package in systemd containers of each target distro and checks that it
# is static, the unit is enabled/active and that uninstalling removes everything.
#
#   agent/docker/test-install.sh <dir with the .deb/.rpm> [distro ...]
#
# Containers share the host kernel: this validates packaging, scripts, glibc independence and the
# unit, not behaviour on old kernels (use the Proxmox VMs for that).
set -uo pipefail

dist="$(realpath "${1:?dir with moxidize-agent .deb/.rpm}")"
shift || true

# name|image|kind
matrix=(
  "centos7|centos:7|rpm"
  "centos8|quay.io/centos/centos:stream8|rpm"
  "ol7|oraclelinux:7|rpm"
  "ol8|oraclelinux:8|rpm"
  "debian12|debian:12|deb"
  "ubuntu26|ubuntu:26.04|deb"
)

deb="$(ls "$dist"/moxidize-agent_*.deb | head -1)"
rpm="$(ls "$dist"/moxidize-agent-*.rpm | head -1)"

check_script() {
  local kind=$1
  cat <<INNER
set -u
fail=0
ok()  { echo "  ok   \$*"; }
bad() { echo "  FAIL \$*"; fail=1; }
BIN=/usr/bin/moxidize-agent
if [ "$kind" = deb ]; then
  dpkg -i /pkg/*.deb >/tmp/inst.log 2>&1 && ok install || { bad install; cat /tmp/inst.log; }
else
  rpm -i /pkg/*.rpm >/tmp/inst.log 2>&1 && ok install || { bad install; cat /tmp/inst.log; }
fi
[ -x \$BIN ] && ok "binary present" || bad "binary missing"
if ldd \$BIN 2>&1 | grep -qiE 'not a dynamic|statically linked'; then ok "static"; else bad "dynamic: \$(ldd \$BIN 2>&1)"; fi
systemctl is-enabled moxidize-agent >/dev/null 2>&1 && ok "unit enabled" || bad "unit not enabled"
sleep 3
systemctl is-active moxidize-agent >/dev/null 2>&1 && ok "unit active" || { bad "unit not active"; systemctl status moxidize-agent --no-pager 2>&1 | tail -8; }
[ -d /var/lib/moxidize-agent ] && ok "state dir /var/lib/moxidize-agent" || bad "state dir missing"
[ "\$(stat -c %a /var/lib/moxidize-agent 2>/dev/null)" = 750 ] && ok "state dir mode 750" || bad "state dir mode \$(stat -c %a /var/lib/moxidize-agent 2>/dev/null)"
[ ! -e /opt/moxidize ] && ok "nothing under /opt/moxidize" || bad "/opt/moxidize exists"
if [ "$kind" = deb ]; then dpkg -r moxidize-agent >/dev/null 2>&1; else rpm -e moxidize-agent >/dev/null 2>&1; fi
[ ! -e \$BIN ] && ok "binary removed" || bad "binary left after uninstall"
ls /usr/lib/systemd/system/moxidize-agent.service /lib/systemd/system/moxidize-agent.service >/dev/null 2>&1 && bad "unit file left after uninstall" || ok "unit file removed"
exit \$fail
INNER
}

rc=0
for entry in "${matrix[@]}"; do
  IFS='|' read -r name image kind <<<"$entry"
  if [ $# -gt 0 ] && ! printf '%s\n' "$@" | grep -qx "$name"; then continue; fi
  echo "== $name ($image, $kind)"
  cid="moxidize-it-$name"
  docker rm -f "$cid" >/dev/null 2>&1
  run=(docker run -d --name "$cid" --privileged --cgroupns=host -v /sys/fs/cgroup:/sys/fs/cgroup:rw
       --tmpfs /run --tmpfs /tmp -v "$dist":/pkg:ro)
  if [ "$kind" = deb ]; then
    # Debian/Ubuntu images ship without systemd: install it, then become PID 1.
    "${run[@]}" --entrypoint bash "$image" -c \
      'apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq systemd systemd-sysv >/dev/null && rm -f /usr/sbin/policy-rc.d && exec /sbin/init' >/dev/null
  else
    "${run[@]}" "$image" /sbin/init >/dev/null
  fi
  # wait until systemd is up as PID 1 (EL8 and the apt install on deb images take a while)
  for _ in $(seq 60); do
    state="$(docker exec "$cid" systemctl is-system-running 2>/dev/null || true)"
    [ "$state" = running ] || [ "$state" = degraded ] && break
    sleep 3
  done
  docker exec -i "$cid" bash -s <<<"$(check_script "$kind")" || rc=1
  docker rm -f "$cid" >/dev/null 2>&1
done
exit $rc
