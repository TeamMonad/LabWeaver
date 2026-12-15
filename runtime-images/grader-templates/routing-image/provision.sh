#!/bin/sh
# Run only inside the offline libguestfs appliance via build.py.
set -eu
[ -d /etc/lw-routing ] && [ -x /usr/local/bin/lw-routing-shell ] && [ -x /usr/local/bin/lw-routing-helper ] || exit 1
for bin in /usr/sbin/sshd /usr/bin/cloud-init /usr/sbin/ip /usr/bin/python3 /usr/sbin/nft; do
    test -x "$bin"
done
chown root:root /usr/local/bin/lw-routing-* /etc/lw-routing
chmod 0755 /usr/local/bin/lw-routing-* /etc/lw-routing
for account in lw-probe lw-student; do
    useradd --system --user-group --no-create-home --home-dir /nonexistent --shell /usr/local/bin/lw-routing-shell "$account"
    passwd -l "$account"
    test "$(id -Gn "$account")" = "$account"
done
useradd --system --no-create-home --home-dir /nonexistent --shell /usr/sbin/nologin lw-route-helper
passwd -l root
rm -f /etc/ssh/ssh_host_* /root/.ssh/authorized_keys
# No default_user, autologin or trusted cloud metadata service. The dedicated
# root-owned NoCloud seed supplies the per-instance host key and restricted CA.
cat > /etc/cloud/cloud.cfg.d/99-lw-routing.cfg <<'EOF'
datasource_list: [NoCloud, None]
users: []
ssh_pwauth: false
disable_root: true
allow_public_ssh_keys: false
ssh_quiet_keygen: true
no_ssh_fingerprints: true
ssh:
  emit_keys_to_console: false
EOF
cat > /etc/ssh/sshd_config <<'EOF'
Port 22
HostKey /etc/ssh/ssh_host_ed25519_key
PermitRootLogin no
AllowUsers lw-probe lw-student
AuthorizedKeysFile /etc/lw-routing/%u
AuthenticationMethods publickey
PasswordAuthentication no
KbdInteractiveAuthentication no
PermitEmptyPasswords no
UsePAM yes
PermitTTY no
DisableForwarding yes
PermitUserEnvironment no
PermitUserRC no
PermitTunnel no
MaxSessions 1
Match User lw-probe
    ForceCommand lw-route-v1
Match User lw-student
    ForceCommand lw-course
EOF
# NoCloud writes the role and host identity before cloud-config. Waiting for
# cloud-final here would cycle through multi-user.target and skip these jobs.
cat > /etc/systemd/system/lw-sshd.service <<'EOF'
[Unit]
After=cloud-config.service
ConditionPathExists=/etc/lw-routing/resource
ConditionPathExists=/etc/ssh/ssh_host_ed25519_key
[Service]
RuntimeDirectory=sshd
RuntimeDirectoryMode=0755
ExecStartPre=/usr/sbin/sshd -t
ExecStart=/usr/sbin/sshd -D -e
Restart=on-failure
[Install]
WantedBy=multi-user.target
EOF
# A socket starts before network setup. The helper verifies the enrolled
# client role on every request, not at socket creation.
cat > /etc/systemd/system/lw-routing.socket <<'EOF'
[Socket]
ListenStream=/run/lw-routing.sock
SocketMode=0600
SocketUser=lw-student
Accept=yes
MaxConnections=2
[Install]
WantedBy=sockets.target
EOF
cat > /etc/systemd/system/lw-routing@.service <<'EOF'
[Service]
User=lw-route-helper
ExecStart=/usr/local/bin/lw-routing-helper
StandardInput=socket
StandardOutput=socket
RuntimeMaxSec=6
NoNewPrivileges=yes
CapabilityBoundingSet=CAP_NET_ADMIN
AmbientCapabilities=CAP_NET_ADMIN
ProtectSystem=strict
ProtectHome=yes
PrivateDevices=yes
PrivateTmp=yes
ProtectKernelTunables=yes
ProtectKernelModules=yes
ProtectControlGroups=yes
RestrictAddressFamilies=AF_UNIX AF_NETLINK
RestrictNamespaces=yes
EOF
# The router may only forward between the two isolated exercise networks.
# No forwarding to or from the pod interface or the project access network.
cat > /etc/lw-routing/forward.nft <<'EOF'
table inet lw_course {
  chain forward {
    type filter hook forward priority filter; policy drop;
    iifname "lan-a" oifname "lan-b" ip saddr 192.168.40.3 ip daddr 192.168.50.3 accept
    iifname "lan-b" oifname "lan-a" ip saddr 192.168.50.3 ip daddr 192.168.40.3 accept
  }
}
EOF
cat > /etc/systemd/system/lw-router.service <<'EOF'
[Unit]
After=cloud-config.service
ConditionPathExists=/etc/lw-routing/role
[Service]
Type=oneshot
ExecCondition=/usr/bin/grep -qx router /etc/lw-routing/role
ExecStart=/usr/sbin/nft -f /etc/lw-routing/forward.nft
ExecStart=/usr/sbin/sysctl -q -w net.ipv4.ip_forward=1
RemainAfterExit=yes
[Install]
WantedBy=multi-user.target
EOF
systemctl mask ssh.socket ssh.service serial-getty@.service getty@.service
systemctl enable lw-sshd.service lw-routing.socket lw-router.service
cloud-init clean --logs --machine-id
