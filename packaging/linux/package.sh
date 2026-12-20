#!/bin/sh
# Builds dist/developer-cloud-<version>-linux-<arch>.tar.gz: devcloud-app (tray + window), devcloud (CLI), desktop entry, icon, systemd unit for headless servers.
# Building needs no GTK/WebKit/AppIndicator headers; running needs fuse3 (fusermount3) and, for the tray, a StatusNotifier host (KDE, GNOME with the AppIndicator extension, ...).
set -eu
cd "$(dirname "$0")/../.."
cargo build --release --locked -p devcloud-app -p devcloud
V=$(cargo pkgid -p devcloud-app | sed 's/.*[#@]//'); A=$(uname -m); N=developer-cloud-$V-linux-$A
D=dist/$N; rm -rf "$D"; mkdir -p "$D"
cp target/release/devcloud-app target/release/devcloud LICENSE packaging/notices/* packaging/linux/devcloud.service "$D/"
target/release/devcloud-app --write-icon 256 "$D/devcloud.png"
cat > "$D/devcloud.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=Developer Cloud
Comment=Moves idle project folders to your archive and brings them back on open
Exec=devcloud-app
Icon=devcloud
Terminal=false
Categories=Development;Utility;
EOF
cat > "$D/install.sh" <<'EOF'
#!/bin/sh
# per-user install, no root: ~/.local/bin, ~/.local/share/applications, icon
set -eu
H=$(dirname "$0"); B=${HOME}/.local
mkdir -p "$B/bin" "$B/share/applications" "$B/share/icons/hicolor/256x256/apps"
cp "$H/devcloud-app" "$H/devcloud" "$B/bin/"
cp "$H/devcloud.png" "$B/share/icons/hicolor/256x256/apps/devcloud.png"
sed "s|^Exec=.*|Exec=$B/bin/devcloud-app|" "$H/devcloud.desktop" > "$B/share/applications/devcloud.desktop"
echo "installed; start 'Developer Cloud' from your menu (autostart can be switched on in its Settings)"
EOF
chmod +x "$D/install.sh"
tar -C dist -czf "dist/$N.tar.gz" "$N" && echo "built dist/$N.tar.gz"
