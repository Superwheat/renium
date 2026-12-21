#!/bin/sh
# One user-domain package for Intel and Apple Silicon. Keep the download
# and verification logic in the same installer as the platform archives.
set -eu
version="$1"
output="$2"
case "$version" in ''|*[!0-9.]*) echo "Expected a release version" >&2; exit 1 ;; esac

stage="$(mktemp -d)"
trap 'rm -rf "$stage"' EXIT
mkdir "$stage/scripts" "$stage/resources"
cp "$(dirname "$0")/renium/package/install.sh" "$stage/scripts/"
sh -n "$stage/scripts/install.sh"
cat > "$stage/scripts/postinstall" <<EOF
#!/bin/sh
set -eu
[ "\$(id -u)" != 0 ] && [ "\$HOME" = "\$2" ] || exit 1
exec /bin/sh "\$(dirname "\$0")/install.sh" "$version"
EOF
chmod +x "$stage/scripts/postinstall"
pkgbuild --nopayload --scripts "$stage/scripts" --identifier com.superwheat.renium \
  --version "$version" "$stage/setup.pkg"

cat > "$stage/resources/welcome.txt" <<EOF
Renium $version

Close Roblox Studio before continuing. You'll need an internet connection.

This installer downloads the right build for your Mac, sets up rbx and the Studio plugin, and connects supported AI tools. It installs the extension in detected copies of VS Code, Cursor and Windsurf.

After installation, reopen Studio and your editor. Open a new terminal to use rbx.
EOF
cat > "$stage/distribution.xml" <<'EOF'
<installer-gui-script minSpecVersion="2">
  <title>Renium</title>
  <options customize="never" hostArchitectures="arm64,x86_64"/>
  <domains enable_anywhere="false" enable_currentUserHome="true" enable_localSystem="false"/>
  <welcome file="welcome.txt" mime-type="text/plain"/>
  <choices-outline><line choice="renium"/></choices-outline>
  <choice id="renium" visible="false"><pkg-ref id="com.superwheat.renium"/></choice>
  <pkg-ref id="com.superwheat.renium">#setup.pkg</pkg-ref>
</installer-gui-script>
EOF
productbuild --distribution "$stage/distribution.xml" --package-path "$stage" \
  --resources "$stage/resources" "$output"
test "$(installer -dominfo -pkg "$output")" = CurrentUserHomeDirectory
