{ pkgs, ... }:
let
  inherit (pkgs) lib;
  onMac = pkgs.stdenv.hostPlatform.isDarwin;
  xcode = import ../../ios.nix { inherit pkgs; };
  harness = import ../../media-harness.nix { inherit pkgs; };

  noMacIos = ''
    echo "dev media ios: requires macOS with Xcode ${xcode.xcodeVersion} to boot the iOS simulator" >&2
    exit 2
  '';

  iosCapture = ''
    require-xcode
    udid="$(checkout-simulator ensure)"
    if [ -z "$udid" ]; then
      echo "dev media ios: checkout-simulator ensure returned no udid" >&2
      exit 1
    fi

    app="ios/build/derived/Build/Products/Debug-iphonesimulator/Lune.app"
    if [ ! -f "$app/Info.plist" ]; then
      echo "dev media ios: missing $app; run 'dev ios build' first" >&2
      exit 2
    fi
    bundle="$(plutil -extract CFBundleIdentifier raw -o - "$app/Info.plist")"

    eval "$(lune-media-harness init "$PWD")"
    trap 'lune-media-harness cleanup "$LUNE_MEDIA_DEMO"' EXIT

    xcrun simctl bootstatus "$udid" -b >/dev/null
    xcrun simctl install "$udid" "$app"
    xcrun simctl launch --terminate-running-process "$udid" "$bundle" >/dev/null
    sleep 3
    xcrun simctl io "$udid" screenshot docs/media/ios-companion.png
    oxipng -o 4 --strip safe --quiet docs/media/ios-companion.png
    echo "dev media ios: captured docs/media/ios-companion.png" >&2
  '';
in
{
  name = "media";
  usage = "[all|desktop|brand|ios]";
  help = "regenerate product screenshots and Moonlight brand assets: brand rasterizes docs/brand/ and iOS AppIcons, desktop runs VHS scene tapes under docs/media/tapes/, ios captures docs/media/ios-companion.png on macOS with Xcode ${xcode.xcodeVersion}";
  tools = [
    pkgs.bash
    pkgs.coreutils
    pkgs.git
    pkgs.oxipng
    pkgs.resvg
    pkgs.vhs
    harness
  ]
  ++ lib.optionals onMac xcode.tools;
  text = ''
    run_brand() {
      local svg
      for svg in docs/brand/favicon.svg docs/brand/wordmark.svg docs/brand/og-card.svg ios/icon/light.svg ios/icon/tinted.svg; do
        if [ ! -f "$svg" ]; then
          echo "dev media brand: missing vector source $svg" >&2
          exit 1
        fi
      done

      resvg --width 180 --height 180 docs/brand/favicon.svg docs/brand/apple-touch-icon.png
      resvg --width 1200 --height 630 docs/brand/og-card.svg docs/brand/og-card.png
      resvg --width 1024 --height 1024 ios/icon/light.svg ios/Lune/Assets.xcassets/AppIcon.appiconset/light.png
      resvg --width 1024 --height 1024 ios/icon/tinted.svg ios/Lune/Assets.xcassets/AppIcon.appiconset/tinted.png

      oxipng -o 4 --strip safe --quiet \
        docs/brand/apple-touch-icon.png \
        docs/brand/og-card.png \
        ios/Lune/Assets.xcassets/AppIcon.appiconset/light.png \
        ios/Lune/Assets.xcassets/AppIcon.appiconset/tinted.png

      echo "dev media brand: updated docs/brand/ and iOS AppIcon PNGs" >&2
    }

    run_desktop() {
      local tape
      for tape in \
        docs/media/tapes/workspace-agents.tape \
        docs/media/tapes/dashboard.tape \
        docs/media/tapes/diff-findings.tape
      do
        if [ ! -f "$tape" ]; then
          echo "dev media desktop: missing VHS tape $tape" >&2
          exit 1
        fi
        vhs "$tape"
      done

      oxipng -o 4 --strip safe --quiet \
        docs/media/lune.png \
        docs/media/workspace-agents.png \
        docs/media/dashboard.png \
        docs/media/diff-findings.png

      echo "dev media desktop: updated docs/media/ desktop PNGs" >&2
    }

    run_ios() {
      ${if onMac then iosCapture else noMacIos}
    }

    case "$#:$*" in
      0: | 1:all)
        run_brand
        run_desktop
        ;;
      1:brand)
        run_brand
        ;;
      1:desktop)
        run_desktop
        ;;
      1:ios)
        run_ios
        ;;
      *)
        echo "usage: dev media [all|desktop|brand|ios]" >&2
        exit 2
        ;;
    esac
  '';
}
