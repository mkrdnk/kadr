# The single release binary has already been built by Cargo. Preserve its bytes.
%global debug_package %{nil}
%global __os_install_post %{nil}
%global __provides_exclude_from ^%{_prefix}/lib/kadr/.*$
%global __requires_exclude_from ^%{_prefix}/lib/kadr/.*$
Name: kadr
Version: %{kadr_version}
Release: 1
Summary: Desktop video application for user-provided sources
License: GPL-3.0-only AND CC0-1.0
URL: https://github.com/mkrdnk/kadr
ExclusiveArch: x86_64

# These are runtime capabilities, including libraries loaded through dlopen.
Requires: libfontconfig.so.1()(64bit)
Requires: libX11.so.6()(64bit)
Requires: libX11-xcb.so.1()(64bit)
Requires: libxcb.so.1()(64bit)
Requires: libxkbcommon.so.0()(64bit)
Requires: libxkbcommon-x11.so.0()(64bit)
Requires: libwayland-client.so.0()(64bit)
Requires: libwayland-cursor.so.0()(64bit)
Requires: libwayland-egl.so.1()(64bit)
Requires: libvulkan.so.1()(64bit)
Requires: dejavu-sans-fonts

%description
Browse video metadata, manage a local library and play video with a
the built-in Kadr player, mpv or VLC.

%install
mkdir -p "%{buildroot}"
cp -a "%{kadr_payload}/." "%{buildroot}/"

%files
%{_bindir}/kadr
%{_prefix}/lib/kadr/
%{_datadir}/applications/dev.kadr.Kadr.desktop
%{_datadir}/icons/hicolor/scalable/apps/dev.kadr.Kadr.svg
%{_datadir}/metainfo/dev.kadr.Kadr.metainfo.xml
%license %{_datadir}/licenses/kadr/
