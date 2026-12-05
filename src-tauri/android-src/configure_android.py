#!/usr/bin/env python3
"""Configure generated Tauri Android project for libmpv, libVLC, Android TV Leanback,
Keep Alive foreground service, external players, and rustls-platform-verifier."""

import pathlib
import re
import shutil
import xml.etree.ElementTree as ET

ROOT = pathlib.Path("src-tauri")
GEN_ANDROID = ROOT / "gen" / "android"
APP_DIR = GEN_ANDROID / "app"
MAIN_DIR = APP_DIR / "src" / "main"
SRC_ANDROID = ROOT / "android-src"
MPV_LIBS = ROOT / "libs" / "android-mpv"

ANDROID_NS = "http://schemas.android.com/apk/res/android"
ET.register_namespace("android", ANDROID_NS)


def android_attr(name: str) -> str:
    return f"{{{ANDROID_NS}}}{name}"


def read_rustls_android_version() -> str:
    lock = (ROOT / "Cargo.lock").read_text(encoding="utf-8")
    m = re.search(
        r'name = "rustls-platform-verifier-android"\s+version = "([^"]+)"',
        lock,
    )
    if not m:
        raise RuntimeError("rustls-platform-verifier-android not found in src-tauri/Cargo.lock")
    return m.group(1)


def copy_native_and_kotlin_sources() -> None:
    # Copy libmpv.so into jniLibs so Gradle packages it into the APK for every ABI
    for abi_dir in MPV_LIBS.iterdir():
        if not abi_dir.is_dir():
            continue
        src_so = abi_dir / "libmpv.so"
        if src_so.exists():
            dst_dir = MAIN_DIR / "jniLibs" / abi_dir.name
            dst_dir.mkdir(parents=True, exist_ok=True)
            shutil.copy2(src_so, dst_dir / "libmpv.so")
            print(f"Copied {src_so} -> {dst_dir / 'libmpv.so'}")

    # Copy custom Kotlin sources
    kt_src = SRC_ANDROID / "java" / "com" / "chair" / "magnolia"
    kt_dst = MAIN_DIR / "java" / "com" / "chair" / "magnolia"
    kt_dst.mkdir(parents=True, exist_ok=True)
    for kt_file in kt_src.glob("*.kt"):
        shutil.copy2(kt_file, kt_dst / kt_file.name)
        print(f"Copied {kt_file} -> {kt_dst / kt_file.name}")

    # Copy Android TV banner drawable
    banner_src = SRC_ANDROID / "res" / "drawable-xhdpi" / "tv_banner.png"
    banner_dst = MAIN_DIR / "res" / "drawable-xhdpi" / "tv_banner.png"
    if banner_src.exists():
        banner_dst.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(banner_src, banner_dst)
        print(f"Copied {banner_src} -> {banner_dst}")


def patch_manifest() -> None:
    manifest_path = MAIN_DIR / "AndroidManifest.xml"
    tree = ET.parse(manifest_path)
    manifest = tree.getroot()

    permissions = [
        "android.permission.INTERNET",
        "android.permission.ACCESS_NETWORK_STATE",
        "android.permission.WAKE_LOCK",
        "android.permission.FOREGROUND_SERVICE",
        "android.permission.FOREGROUND_SERVICE_DATA_SYNC",
        "android.permission.POST_NOTIFICATIONS",
    ]
    existing_perms = {
        el.get(android_attr("name"))
        for el in manifest.findall("uses-permission")
    }
    for perm in permissions:
        if perm not in existing_perms:
            el = ET.Element("uses-permission", {android_attr("name"): perm})
            manifest.insert(0, el)

    features = [
        ("android.hardware.touchscreen", "false"),
        ("android.software.leanback", "false"),
    ]
    existing_features = {
        el.get(android_attr("name"))
        for el in manifest.findall("uses-feature")
    }
    for feat_name, required in features:
        if feat_name not in existing_features:
            el = ET.Element(
                "uses-feature",
                {
                    android_attr("name"): feat_name,
                    android_attr("required"): required,
                },
            )
            manifest.insert(0, el)

    # Package visibility for external video players on Android 11+
    if manifest.find("queries") is None:
        queries = ET.Element("queries")
        for pkg in (
            "org.videolan.vlc",
            "com.mxtech.videoplayer.pro",
            "com.mxtech.videoplayer.ad",
            "com.brouken.player",
            "org.courville.nova",
        ):
            ET.SubElement(queries, "package", {android_attr("name"): pkg})
        intent_el = ET.SubElement(queries, "intent")
        ET.SubElement(intent_el, "action", {android_attr("name"): "android.intent.action.VIEW"})
        ET.SubElement(intent_el, "data", {android_attr("mimeType"): "video/*"})
        manifest.insert(0, queries)

    app_el = manifest.find("application")
    assert app_el is not None, "Missing <application> in AndroidManifest.xml"
    app_el.set(android_attr("usesCleartextTraffic"), "true")
    app_el.set(android_attr("banner"), "@drawable/tv_banner")

    for act in app_el.findall("activity"):
        name = act.get(android_attr("name"), "")
        if name.endswith("MainActivity"):
            act.set(
                android_attr("configChanges"),
                "orientation|keyboardHidden|keyboard|screenSize|smallestScreenSize|locale|layoutDirection|fontScale|screenLayout|density|uiMode",
            )
            # Ensure LEANBACK_LAUNCHER category is present for Android TV / Google TV / Fire TV
            has_leanback = False
            main_filter = None
            for flt in act.findall("intent-filter"):
                actions = [a.get(android_attr("name")) for a in flt.findall("action")]
                cats = [c.get(android_attr("name")) for c in flt.findall("category")]
                if "android.intent.action.MAIN" in actions:
                    main_filter = flt
                if "android.intent.category.LEANBACK_LAUNCHER" in cats:
                    has_leanback = True
            if main_filter is not None and not has_leanback:
                ET.SubElement(
                    main_filter,
                    "category",
                    {android_attr("name"): "android.intent.category.LEANBACK_LAUNCHER"},
                )

    # Register Keep Alive foreground service
    existing_services = {
        s.get(android_attr("name")) for s in app_el.findall("service")
    }
    if ".MagnoliaKeepAliveService" not in existing_services:
        ET.SubElement(
            app_el,
            "service",
            {
                android_attr("name"): ".MagnoliaKeepAliveService",
                android_attr("exported"): "false",
                android_attr("foregroundServiceType"): "dataSync",
            },
        )

    ET.indent(tree, space="    ")
    tree.write(manifest_path, encoding="utf-8", xml_declaration=True)
    print("Patched AndroidManifest.xml:")
    print(manifest_path.read_text(encoding="utf-8"))


def patch_gradle() -> None:
    ver = read_rustls_android_version()
    print(f"Detected rustls-platform-verifier-android version: {ver}")

    repo_url = "https://github.com/rustls/rustls-platform-verifier/raw/maven-archive/android-release-support/maven/"

    # Add Maven repo to root build.gradle.kts (allprojects) and app/build.gradle.kts
    root_gradle = GEN_ANDROID / "build.gradle.kts"
    if root_gradle.exists():
        txt = root_gradle.read_text(encoding="utf-8")
        if repo_url not in txt:
            if "allprojects {" in txt and "repositories {" in txt:
                txt = txt.replace(
                    "allprojects {\n    repositories {",
                    f'allprojects {{\n    repositories {{\n        maven {{ url = uri("{repo_url}") }}',
                    1,
                )
            else:
                txt += f'\nallprojects {{\n    repositories {{\n        maven {{ url = uri("{repo_url}") }}\n    }}\n}}\n'
            root_gradle.write_text(txt, encoding="utf-8")
            print("Added rustls Maven repo to root build.gradle.kts")

    app_gradle = APP_DIR / "build.gradle.kts"
    txt = app_gradle.read_text(encoding="utf-8")

    # Ensure minSdk >= 24 (needed for rustls-platform-verifier + MediaCodec)
    txt = re.sub(r"minSdk\s*=\s*\d+", "minSdk = 24", txt)

    # Add Maven repo block directly before dependencies { (never above imports/plugins!)
    if repo_url not in txt:
        assert "dependencies {" in txt, "Missing dependencies block in app/build.gradle.kts"
        txt = txt.replace(
            "dependencies {",
            f'repositories {{\n    mavenCentral()\n    maven {{ url = uri("{repo_url}") }}\n}}\n\ndependencies {{',
            1,
        )

    dep_line = f'    implementation("org.rustls:rustls-platform-verifier:{ver}")'
    if "org.rustls:rustls-platform-verifier" not in txt:
        assert "dependencies {" in txt, "Missing dependencies block in app/build.gradle.kts"
        txt = txt.replace("dependencies {", f"dependencies {{\n{dep_line}", 1)

    vlc_dep_line = '    implementation("org.videolan.android:libvlc-all:3.6.0")'
    if "org.videolan.android:libvlc-all" not in txt:
        assert "dependencies {" in txt, "Missing dependencies block in app/build.gradle.kts"
        txt = txt.replace("dependencies {", f"dependencies {{\n{vlc_dep_line}", 1)

    app_gradle.write_text(txt, encoding="utf-8")
    print("Patched app/build.gradle.kts")

    # Proguard keep rules
    proguard_path = APP_DIR / "proguard-rules.pro"
    existing_pg = proguard_path.read_text(encoding="utf-8") if proguard_path.exists() else ""
    extra_rules = (
        "\n-keep, includedescriptorclasses class org.rustls.platformverifier.** { *; }\n"
        "-keep class org.videolan.libvlc.** { *; }\n"
        "-keep class com.chair.magnolia.MagnoliaBridge { *; }\n"
        "-keep class com.chair.magnolia.MagnoliaKeepAliveService { *; }\n"
        "-keep class com.chair.magnolia.VlcPlayerController { *; }\n"
        "-keep class com.chair.magnolia.MainActivity$MagnoliaWebInterface { *; }\n"
        "-keepclassmembers class * { @android.webkit.JavascriptInterface <methods>; }\n"
    )
    if "org.rustls.platformverifier" not in existing_pg:
        proguard_path.write_text(existing_pg + extra_rules, encoding="utf-8")
        print("Updated proguard-rules.pro")
    elif "org.videolan.libvlc" not in existing_pg:
        vlc_rules = (
            "\n-keep class org.videolan.libvlc.** { *; }\n"
            "-keep class com.chair.magnolia.VlcPlayerController { *; }\n"
        )
        proguard_path.write_text(existing_pg + vlc_rules, encoding="utf-8")
        print("Added libVLC rules to proguard-rules.pro")


def main() -> None:
    copy_native_and_kotlin_sources()
    patch_manifest()
    patch_gradle()
    print("Android configuration complete.")


if __name__ == "__main__":
    main()
