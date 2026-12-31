// Adds the Apple Watch app to the Xcode project that `tauri ios init` makes
// in src-tauri/gen/apple (that folder isn't kept in git). Run it after
// scripts/ios-widgets.mjs, after every init, and whenever this file changes.
// It is safe to run again.
//
//   node scripts/ios-watch.mjs                 write the extra spec and regenerate
//   node scripts/ios-watch.mjs --no-generate   write it, skip xcodegen
//
// What it does: writes platter-watch.yml next to project.yml, adds it to
// project.yml's include list, gives the watch app the phone app's icon, and
// runs xcodegen. The extra spec adds the watch app (src-tauri/ios/Watch),
// built into the phone app's Watch folder. The phone's side of the session
// (src-tauri/ios/App/WatchLink.swift) is already in the app through the
// widgets' spec.
//
// The signing team comes from APPLE_DEVELOPMENT_TEAM, as for the app. It is
// only ever written inside gen/apple.

import { execFileSync } from "node:child_process";
import { copyFileSync, existsSync, mkdirSync, readdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

const ROOT = fileURLToPath(new URL("..", import.meta.url));
const GEN = join(ROOT, "src-tauri", "gen", "apple");
const SPEC = join(GEN, "project.yml");
const EXTRA = "platter-watch.yml";
const PHONE_ID = "com.silvercyclops999.platter";
const WATCH_ID = `${PHONE_ID}.watchkitapp`;
const TARGET = "PlatterWatch";
// From gen/apple to the tracked Swift sources.
const IOS = "../../ios";

function fail(msg) {
  console.error(`ios-watch: ${msg}`);
  process.exit(1);
}

if (!existsSync(SPEC)) fail(`no ${SPEC}. Run \`npm run tauri ios init\` first.`);
let spec = readFileSync(SPEC, "utf8");
const name = /^name:\s*(\S+)/m.exec(spec)?.[1];
if (!name) fail("project.yml has no name");
const appTarget = `${name}_iOS`;
if (!spec.includes("platter-widgets.yml")) fail("run scripts/ios-widgets.mjs first: the phone's side of the watch is added with the widgets.");

// The phone app's biggest icon, for the watch. Tauri writes them when the
// icons are made (`tauri icon`); without them the watch app has none.
function phoneIcon() {
  const dir = join(GEN, "Assets.xcassets", "AppIcon.appiconset");
  if (!existsSync(dir)) return null;
  const pngs = readdirSync(dir).filter((f) => f.endsWith(".png"));
  pngs.sort((a, b) => statSync(join(dir, b)).size - statSync(join(dir, a)).size || a.localeCompare(b));
  return pngs.length ? join(dir, pngs[0]) : null;
}

const assets = join(GEN, TARGET, "Assets.xcassets");
const iconSet = join(assets, "AppIcon.appiconset");
mkdirSync(iconSet, { recursive: true });
writeFileSync(join(assets, "Contents.json"), JSON.stringify({ info: { author: "xcode", version: 1 } }, null, 2) + "\n");
const icon = phoneIcon();
const images = [{ idiom: "universal", platform: "watchos", size: "1024x1024", ...(icon ? { filename: "AppIcon.png" } : {}) }];
if (icon) copyFileSync(icon, join(iconSet, "AppIcon.png"));
writeFileSync(join(iconSet, "Contents.json"), JSON.stringify({ images, info: { author: "xcode", version: 1 } }, null, 2) + "\n");

const team = process.env.APPLE_DEVELOPMENT_TEAM?.trim();

// The watch app must carry the phone app's version. The app's Info.plist
// gets it from Tauri at each build, so copy it across as the watch app is built.
const copyVersion = [
  'app="${SRCROOT}/' + appTarget + '/Info.plist"',
  'out="${TARGET_BUILD_DIR}/${INFOPLIST_PATH}"',
  '[ -f "$app" ] || exit 0',
  'for key in CFBundleShortVersionString CFBundleVersion; do',
  '  v=$(/usr/libexec/PlistBuddy -c "Print :$key" "$app" 2>/dev/null) || continue',
  '  /usr/libexec/PlistBuddy -c "Set :$key $v" "$out"',
  "done",
].join("\n");

// The watch app is built inside the phone app's build, into its Watch
// folder. Not as a plain target dependency: Tauri builds the app with
// `xcodebuild -sdk iphoneos` (or iphonesimulator), which would build the
// watch app for the phone too. So it is built here with the watch's own
// SDK, in a clean environment so the phone build's settings don't leak in.
const embedWatch = [
  'case "$PLATFORM_NAME" in',
  "  iphoneos) wsdk=watchos ;;",
  "  iphonesimulator) wsdk=watchsimulator ;;",
  '  *) echo "no watch app for $PLATFORM_NAME"; exit 0 ;;',
  "esac",
  'out="${TEMP_DIR}/watch-build"',
  'app="$out/${CONFIGURATION}-${wsdk}/' + TARGET + '.app"',
  '# A copy from an earlier build must never stand in for this one.',
  'rm -rf "$app"',
  'sign=""',
  'if [ "$wsdk" = watchsimulator ] || [ "${CODE_SIGNING_ALLOWED:-YES}" = NO ]; then sign="CODE_SIGNING_ALLOWED=NO"; fi',
  'env -i PATH="/usr/bin:/bin:/usr/sbin:/sbin" HOME="$HOME" DEVELOPER_DIR="$DEVELOPER_DIR" \\',
  '  xcodebuild -project "$PROJECT_FILE_PATH" -target ' + TARGET + ' -sdk "$wsdk" -configuration "$CONFIGURATION" \\',
  '  -allowProvisioningUpdates SYMROOT="$out" OBJROOT="$out/obj" $sign build -quiet \\',
  '  || { echo "error: the watch app didn\'t build"; exit 1; }',
  '[ -d "$app" ] || { echo "error: the watch app wasn\'t built"; exit 1; }',
  'dest="${TARGET_BUILD_DIR}/${CONTENTS_FOLDER_PATH}/Watch"',
  'rm -rf "$dest" && mkdir -p "$dest"',
  'cp -R "$app" "$dest/"',
].join("\n");

const extra = {
  targets: {
    // Merged into the app target that Tauri's spec defines.
    [appTarget]: {
      postBuildScripts: [{ name: "Build the watch app into the Watch folder", script: embedWatch, basedOnDependencyAnalysis: false }],
    },
    [TARGET]: {
      type: "application",
      platform: "watchOS",
      deploymentTarget: "10.0",
      sources: [{ path: `${IOS}/Watch` }, { path: `${TARGET}/Assets.xcassets` }],
      info: {
        path: `${TARGET}/Info.plist`,
        properties: {
          CFBundleDisplayName: "Platter",
          CFBundleShortVersionString: "1.0",
          CFBundleVersion: "1",
          WKApplication: true,
          // Songs kept on the watch play on with the screen off.
          UIBackgroundModes: ["audio"],
          WKCompanionAppBundleIdentifier: PHONE_ID,
          // Comes with the iPhone app; the songs kept on it play without the phone.
          WKRunsIndependentlyOfCompanionApp: false,
          UISupportedInterfaceOrientations: ["UIInterfaceOrientationPortrait", "UIInterfaceOrientationPortraitUpsideDown"],
        },
      },
      settings: {
        base: {
          PRODUCT_BUNDLE_IDENTIFIER: WATCH_ID,
          PRODUCT_NAME: TARGET,
          SWIFT_VERSION: "5.0",
          TARGETED_DEVICE_FAMILY: "4",
          SDKROOT: "watchos",
          CODE_SIGN_STYLE: "Automatic",
          SKIP_INSTALL: "YES",
          ASSETCATALOG_COMPILER_APPICON_NAME: "AppIcon",
          ENABLE_USER_SCRIPT_SANDBOXING: "NO",
          ...(team ? { DEVELOPMENT_TEAM: team } : {}),
        },
      },
      postBuildScripts: [{ name: "Take the app's version", script: copyVersion, basedOnDependencyAnalysis: false }],
    },
  },
};

// JSON is YAML, so xcodegen reads this as it is.
writeFileSync(join(GEN, EXTRA), `# Written by scripts/ios-watch.mjs. Don't edit: run the script again.\n${JSON.stringify(extra, null, 2)}\n`);

// Add it to the include list, after what's there (the widgets' spec first).
if (!spec.includes(EXTRA)) {
  const lines = spec.split("\n");
  const at = lines.findIndex((l) => /^include:\s*$/.test(l));
  if (at < 0) fail("project.yml has no include list; run scripts/ios-widgets.mjs first.");
  let end = at + 1;
  while (end < lines.length && /^\s+-\s/.test(lines[end])) end++;
  lines.splice(end, 0, `  - ${EXTRA}`);
  spec = lines.join("\n");
  writeFileSync(SPEC, spec);
}

console.log(
  `ios-watch: ${EXTRA} written${icon ? "" : " (no phone icon yet: run `tauri icon` first)"}${team ? "" : " (no APPLE_DEVELOPMENT_TEAM: the watch app isn't signed)"}`,
);

if (!process.argv.includes("--no-generate")) {
  execFileSync("xcodegen", ["generate", "--spec", SPEC], { cwd: GEN, stdio: "inherit" });
}
