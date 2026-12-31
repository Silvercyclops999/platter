// Adds Platter to the iPhone's Share menu: a share extension in the Xcode
// project that `tauri ios init` makes in src-tauri/gen/apple (that folder
// isn't kept in git). Run it after every init, and whenever this file
// changes. It is safe to run again. Run it after scripts/ios-widgets.mjs,
// which stops if another script made the include list first.
//
//   node scripts/ios-share.mjs                 write the extra spec and regenerate
//   node scripts/ios-share.mjs --no-generate   write it, skip xcodegen
//
// What it does: writes platter-share.yml next to project.yml, adds it to
// project.yml's include list, and runs xcodegen. The extra spec adds the
// extension (src-tauri/ios/Share) and embeds it in the app. The extension
// only opens platter://open?url=<link> in the app, so it needs no App Group
// or other entitlement.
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
const EXTRA = "platter-share.yml";
const SHARE_ID = "com.silvercyclops999.platter.share";
// From gen/apple to the tracked Swift sources.
const IOS = "../../ios";

function fail(msg) {
  console.error(`ios-share: ${msg}`);
  process.exit(1);
}

if (!existsSync(SPEC)) fail(`no ${SPEC}. Run \`npm run tauri ios init\` first.`);
const spec = readFileSync(SPEC, "utf8");
const name = /^name:\s*(\S+)/m.exec(spec)?.[1];
if (!name) fail("project.yml has no name");
const appTarget = `${name}_iOS`;
const team = process.env.APPLE_DEVELOPMENT_TEAM?.trim();

// An extension must carry the app's version. The app's Info.plist gets it
// from Tauri at each build, so copy it across as the extension is built.
const copyVersion = [
  'app="${SRCROOT}/' + appTarget + '/Info.plist"',
  'out="${TARGET_BUILD_DIR}/${INFOPLIST_PATH}"',
  '[ -f "$app" ] || exit 0',
  "for key in CFBundleShortVersionString CFBundleVersion; do",
  '  v=$(/usr/libexec/PlistBuddy -c "Print :$key" "$app" 2>/dev/null) || continue',
  '  /usr/libexec/PlistBuddy -c "Set :$key $v" "$out"',
  "done",
].join("\n");

const extra = {
  targets: {
    // Merged into the app target that Tauri's spec defines.
    [appTarget]: {
      dependencies: [{ target: "PlatterShare", embed: true }],
    },
    PlatterShare: {
      type: "app-extension",
      platform: "iOS",
      deploymentTarget: "16.0",
      sources: [{ path: `${IOS}/Share` }],
      dependencies: [{ sdk: "UniformTypeIdentifiers.framework" }],
      info: {
        path: "PlatterShare/Info.plist",
        properties: {
          CFBundleDisplayName: "Platter",
          CFBundleShortVersionString: "1.0",
          CFBundleVersion: "1",
          NSExtension: {
            NSExtensionPointIdentifier: "com.apple.share-services",
            NSExtensionPrincipalClass: "ShareViewController",
            NSExtensionAttributes: {
              // A link, or text that may hold one.
              NSExtensionActivationRule: {
                NSExtensionActivationSupportsWebURLWithMaxCount: 1,
                NSExtensionActivationSupportsText: true,
              },
            },
          },
        },
      },
      settings: {
        base: {
          PRODUCT_BUNDLE_IDENTIFIER: SHARE_ID,
          PRODUCT_NAME: "PlatterShare",
          SWIFT_VERSION: "5.0",
          TARGETED_DEVICE_FAMILY: "1,2",
          CODE_SIGN_STYLE: "Automatic",
          SKIP_INSTALL: "YES",
          APPLICATION_EXTENSION_API_ONLY: "YES",
          ENABLE_USER_SCRIPT_SANDBOXING: "NO",
          ...(team ? { DEVELOPMENT_TEAM: team } : {}),
        },
      },
      postBuildScripts: [{ name: "Take the app's version", script: copyVersion, basedOnDependencyAnalysis: false }],
    },
  },
};

// JSON is YAML, so xcodegen reads this as it is.
writeFileSync(join(GEN, EXTRA), `# Written by scripts/ios-share.mjs. Don't edit: run the script again.\n${JSON.stringify(extra, null, 2)}\n`);

// Join the include list, whichever extension script made it.
if (!spec.includes(EXTRA)) {
  if (/^include:\s*\[/m.test(spec)) fail(`project.yml has its include list on one line; add ${EXTRA} to it by hand.`);
  const next = /^include:\s*$/m.test(spec) ? spec.replace(/^include:\s*$/m, `include:\n  - ${EXTRA}`) : `include:\n  - ${EXTRA}\n${spec}`;
  writeFileSync(SPEC, next);
}

console.log(`ios-share: ${EXTRA} written${team ? "" : " (no APPLE_DEVELOPMENT_TEAM: the share extension isn't signed for a phone)"}`);

if (!process.argv.includes("--no-generate")) {
  execFileSync("xcodegen", ["generate", "--spec", SPEC], { cwd: GEN, stdio: "inherit" });
}
