// Adds the iPhone widgets to the Xcode project that `tauri ios init` makes in
// src-tauri/gen/apple (that folder isn't kept in git). Run it after every
// init, and whenever this file changes. It is safe to run again.
//
//   node scripts/ios-widgets.mjs            write the extra spec and regenerate
//   node scripts/ios-widgets.mjs --no-generate   write it, skip xcodegen
//
// What it does: writes platter-widgets.yml next to project.yml, adds it to
// project.yml's include list, and runs xcodegen. The extra spec adds the
// widget extension (src-tauri/ios/Widgets, which also draws the card with
// the song's words that CarPlay shows), the app's Swift side
// (src-tauri/ios/App), the files both share (src-tauri/ios/Shared), and the
// App Group both need to share what's playing. The app's entitlements keep
// everything already in them (CarPlay, Siri).
//
// The signing team comes from APPLE_DEVELOPMENT_TEAM, as for the app. It is
// only ever written inside gen/apple.

import { execFileSync } from "node:child_process";
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

const ROOT = fileURLToPath(new URL("..", import.meta.url));
const GEN = join(ROOT, "src-tauri", "gen", "apple");
const SPEC = join(GEN, "project.yml");
const EXTRA = "platter-widgets.yml";
const APP_GROUP = "group.com.silvercyclops999.platter";
const WIDGETS_ID = "com.silvercyclops999.platter.widgets";
// From gen/apple to the tracked Swift sources.
const IOS = "../../ios";

function fail(msg) {
  console.error(`ios-widgets: ${msg}`);
  process.exit(1);
}

if (!existsSync(SPEC)) fail(`no ${SPEC}. Run \`npm run tauri ios init\` first.`);
const spec = readFileSync(SPEC, "utf8");
const name = /^name:\s*(\S+)/m.exec(spec)?.[1];
if (!name) fail("project.yml has no name");
const appTarget = `${name}_iOS`;

// The app's entitlements as they are now, so nothing in them is lost when
// xcodegen rewrites the file from the spec.
function readEntitlements(path) {
  if (!existsSync(path)) return {};
  try {
    return JSON.parse(execFileSync("plutil", ["-convert", "json", "-o", "-", path], { encoding: "utf8" }));
  } catch {
    // An empty file, or no plutil (not a Mac): start from nothing.
    return {};
  }
}

function withGroup(ent) {
  const groups = new Set(ent["com.apple.security.application-groups"] ?? []);
  groups.add(APP_GROUP);
  return { ...ent, "com.apple.security.application-groups": [...groups].sort() };
}

// Keys in a fixed order, so running the script again writes the same file.
function sorted(obj) {
  return Object.fromEntries(Object.keys(obj).sort().map((k) => [k, obj[k]]));
}

const appEntitlements = sorted(
  withGroup({
    ...readEntitlements(join(GEN, appTarget, `${appTarget}.entitlements`)),
    // Apple granted CarPlay Audio for this app id.
    "com.apple.developer.carplay-audio": true,
  }),
);

const team = process.env.APPLE_DEVELOPMENT_TEAM?.trim();

// The widgets must carry the app's version. The app's Info.plist gets it
// from Tauri at each build, so copy it across as the extension is built.
const copyVersion = [
  'app="${SRCROOT}/' + appTarget + '/Info.plist"',
  'out="${TARGET_BUILD_DIR}/${INFOPLIST_PATH}"',
  '[ -f "$app" ] || exit 0',
  'for key in CFBundleShortVersionString CFBundleVersion; do',
  '  v=$(/usr/libexec/PlistBuddy -c "Print :$key" "$app" 2>/dev/null) || continue',
  '  /usr/libexec/PlistBuddy -c "Set :$key $v" "$out"',
  "done",
].join("\n");

const extra = {
  targets: {
    // Merged into the app target that Tauri's spec defines.
    [appTarget]: {
      sources: [{ path: `${IOS}/Shared` }, { path: `${IOS}/App` }],
      dependencies: [{ target: "PlatterWidgets", embed: true }],
      settings: {
        base: {
          SWIFT_VERSION: "5.0",
          SWIFT_OBJC_BRIDGING_HEADER: `$(SRCROOT)/${IOS}/App/Platter-Bridging-Header.h`,
        },
      },
      entitlements: { properties: appEntitlements },
    },
    PlatterWidgets: {
      type: "app-extension",
      platform: "iOS",
      deploymentTarget: "18.0",
      sources: [{ path: `${IOS}/Shared` }, { path: `${IOS}/Widgets` }],
      dependencies: [
        { sdk: "WidgetKit.framework" },
        { sdk: "SwiftUI.framework" },
        { sdk: "AppIntents.framework" },
        { sdk: "ActivityKit.framework" },
      ],
      info: {
        path: "PlatterWidgets/Info.plist",
        properties: {
          CFBundleDisplayName: "Platter",
          CFBundleShortVersionString: "1.0",
          CFBundleVersion: "1",
          NSExtension: { NSExtensionPointIdentifier: "com.apple.widgetkit-extension" },
        },
      },
      entitlements: {
        path: "PlatterWidgets/PlatterWidgets.entitlements",
        properties: { "com.apple.security.application-groups": [APP_GROUP] },
      },
      settings: {
        base: {
          PRODUCT_BUNDLE_IDENTIFIER: WIDGETS_ID,
          PRODUCT_NAME: "PlatterWidgets",
          SWIFT_VERSION: "5.0",
          TARGETED_DEVICE_FAMILY: "1,2",
          CODE_SIGN_STYLE: "Automatic",
          SKIP_INSTALL: "YES",
          ENABLE_USER_SCRIPT_SANDBOXING: "NO",
          ...(team ? { DEVELOPMENT_TEAM: team } : {}),
        },
      },
      postBuildScripts: [{ name: "Take the app's version", script: copyVersion, basedOnDependencyAnalysis: false }],
    },
  },
};

// JSON is YAML, so xcodegen reads this as it is.
writeFileSync(join(GEN, EXTRA), `# Written by scripts/ios-widgets.mjs. Don't edit: run the script again.\n${JSON.stringify(extra, null, 2)}\n`);

if (!spec.includes(EXTRA)) {
  // Another script (the share extension's) may have started the list already.
  const list = /^include:[ \t]*\n/m;
  if (list.test(spec)) writeFileSync(SPEC, spec.replace(list, (m) => `${m}  - ${EXTRA}\n`));
  else if (/^include:/m.test(spec)) fail("project.yml's include list isn't a plain list; add platter-widgets.yml to it by hand.");
  else writeFileSync(SPEC, `include:\n  - ${EXTRA}\n${spec}`);
}

console.log(`ios-widgets: ${EXTRA} written${team ? "" : " (no APPLE_DEVELOPMENT_TEAM: the widgets aren't signed for a phone)"}`);

if (!process.argv.includes("--no-generate")) {
  execFileSync("xcodegen", ["generate", "--spec", SPEC], { cwd: GEN, stdio: "inherit" });
}
