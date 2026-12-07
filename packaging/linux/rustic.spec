Name:           rustic-browser
Version:        0.1.0
Release:        1%{?dist}
Summary:        Original, safe-Rust web browser
License:        MPL-2.0
URL:            https://github.com/MoeJoe37/Rustic

BuildRequires:  cargo >= 1.85
BuildRequires:  desktop-file-utils

%description
Rustic is an original web browser written from scratch in safe Rust with
process sandboxing, post-quantum TLS 1.3, content blocking, PDF viewer
and in-window developer tools.

%build
cargo build --release --locked -p rustic-cli --bin rustic

%install
install -Dm755 target/release/rustic %{buildroot}%{_bindir}/rustic
install -Dm644 assets/desktop/rustic.desktop %{buildroot}%{_datadir}/applications/rustic.desktop
install -Dm644 assets/icons/rustic.svg %{buildroot}%{_datadir}/icons/hicolor/scalable/apps/rustic.svg
install -Dm644 packaging/linux/org.rusticbrowser.Rustic.metainfo.xml \
  %{buildroot}%{_datadir}/metainfo/org.rusticbrowser.Rustic.metainfo.xml

%check
desktop-file-validate %{buildroot}%{_datadir}/applications/rustic.desktop

%files
%{_bindir}/rustic
%{_datadir}/applications/rustic.desktop
%{_datadir}/icons/hicolor/scalable/apps/rustic.svg
%{_datadir}/metainfo/org.rusticbrowser.Rustic.metainfo.xml
