import { describe, expect, it } from "vitest";

const sources = import.meta.glob<string>(["../**/*.{ts,tsx}", "!../test/**"], { query: "?raw", import: "default", eager: true });

/**
 * In an app build the phone's styles are one file, in the order they're
 * imported: the pages' own rules have to come after the ones they refine.
 */
describe("the phone's styles", () => {
  it("parity.css comes in once, right after phone.css", () => {
    const users = Object.keys(sources).filter((f) => /import "[^"]*parity\.css"/.test(sources[f]));
    expect(users).toEqual(["../phone/PhoneShell.tsx"]);
    expect(sources["../phone/PhoneShell.tsx"]).toMatch(/import "\.\/phone\.css";\r?\nimport "\.\/pages\/parity\.css";/);
  });

  it("the shell comes after the shared styles", () => {
    const main = sources["../main.tsx"];
    expect(main.indexOf('"./firstShell"')).toBeGreaterThan(main.lastIndexOf('.css"'));
  });
});
