"""Validation tests for P3 desktop packaging artifacts (ship.linux, ship.windows, ship.macos)."""

from __future__ import annotations

import pathlib
import unittest
import xml.etree.ElementTree as ET


REPO_ROOT = pathlib.Path(__file__).resolve().parents[2]
PACKAGING = REPO_ROOT / "packaging"


class PackagingTests(unittest.TestCase):
    def test_linux_packages_flatpak_deb_rpm_and_appstream(self) -> None:
        flatpak = (PACKAGING / "linux/org.rusticbrowser.Rustic.yml").read_text(encoding="utf-8")
        self.assertIn("app-id: org.rusticbrowser.Rustic", flatpak)
        self.assertIn("assets/desktop/rustic.desktop", flatpak)
        self.assertIn("assets/icons/rustic.ico", flatpak)
        self.assertIn("org.rusticbrowser.Rustic.metainfo.xml", flatpak)

        metainfo_path = PACKAGING / "linux/org.rusticbrowser.Rustic.metainfo.xml"
        root = ET.parse(metainfo_path).getroot()
        self.assertEqual(root.tag, "component")
        self.assertEqual(root.findtext("id"), "org.rusticbrowser.Rustic")
        self.assertEqual(root.findtext("launchable"), "rustic.desktop")
        self.assertEqual(root.findtext("icon"), "rustic")

        deb_script = (PACKAGING / "linux/build-deb.sh").read_text(encoding="utf-8")
        self.assertIn("dpkg-deb --build", deb_script)
        self.assertIn("assets/desktop/rustic.desktop", deb_script)
        self.assertIn("assets/icons/rustic.ico", deb_script)

        rpm_spec = (PACKAGING / "linux/rustic.spec").read_text(encoding="utf-8")
        self.assertIn("Name:           rustic-browser", rpm_spec)
        self.assertIn("desktop-file-validate", rpm_spec)
        self.assertIn("assets/desktop/rustic.desktop", rpm_spec)
        self.assertIn("assets/icons/rustic.ico", rpm_spec)

        # Referenced desktop entry and app icon exist in assets/.
        self.assertTrue((REPO_ROOT / "assets/desktop/rustic.desktop").is_file())
        self.assertTrue((REPO_ROOT / "assets/icons/rustic.ico").is_file())

    def test_windows_installer_wix_and_nsis_include_start_menu_and_uninstall(self) -> None:
        wxs_path = PACKAGING / "windows/rustic.wxs"
        root = ET.parse(wxs_path).getroot()
        wxs_text = wxs_path.read_text(encoding="utf-8")
        self.assertTrue(root.tag.endswith("Wix"))
        self.assertIn("ProgramMenuFolder", wxs_text)
        self.assertIn("RusticStartMenuShortcut", wxs_text)
        self.assertIn('On="uninstall"', wxs_text)
        self.assertIn("URLAssociations", wxs_text)

        nsi = (PACKAGING / "windows/rustic.nsi").read_text(encoding="utf-8")
        self.assertIn("$SMPROGRAMS", nsi)
        self.assertIn("WriteUninstaller", nsi)
        self.assertIn('Section "Uninstall"', nsi)
        self.assertIn("UninstallString", nsi)

    def test_macos_app_bundle_plist_entitlements_signing_and_notarization(self) -> None:
        info_path = PACKAGING / "macos/Info.plist"
        info_root = ET.parse(info_path).getroot()
        self.assertEqual(info_root.tag, "plist")
        info_text = info_path.read_text(encoding="utf-8")
        self.assertIn("org.rusticbrowser.Rustic", info_text)
        self.assertIn("CFBundleURLSchemes", info_text)
        self.assertIn("<string>https</string>", info_text)

        ent_path = PACKAGING / "macos/entitlements.plist"
        ent_root = ET.parse(ent_path).getroot()
        self.assertEqual(ent_root.tag, "plist")
        ent_text = ent_path.read_text(encoding="utf-8")
        self.assertIn("com.apple.security.network.client", ent_text)

        bundle_sh = (PACKAGING / "macos/bundle.sh").read_text(encoding="utf-8")
        self.assertIn("codesign --force --options runtime --timestamp", bundle_sh)
        self.assertIn("xcrun notarytool submit", bundle_sh)
        self.assertIn("xcrun stapler staple", bundle_sh)


if __name__ == "__main__":
    unittest.main()
