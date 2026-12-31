import { describe, expect, it } from "vitest";
import * as P from "../join/protocol";

// Made by Platter's own side (src-tauri social::listen::tests::what_this_side_seals_for_the_join_page).
const HOST_PUBLIC = "V9tLNZ8jrl4Ubk4lEgVnBHIlBjSMFQwUdT0Mkz0E1CE";
const WELCOME =
  "h27rKE3HfhIHgKhKwySZJhyx0sjLnh7B3vz9pHX35nSyq7PGJgGQZVq8bZYTa7eKe33GhamifWldbeJYv_8Zmokmmc8fyYSbGGndwDxWYlt8ENgeTp6-irj4qIFaPZwx8b-5XAW6lu7PiJRAKZmVBCeru6Q2xsah-xfaf4dxRyONBB6enqMd2bbUeFn9QOjQjNQzC5NupvPbt8Ps9dx31tWKUr5zomWT8hcOL2JGTUGKDXAbZ6qRi2e1h_n8akP1S6aaPb-OeViiBooHng";
const STATE =
  "1.q6T0lysbaD3Jbfjb3rtRt9_oSf00v1yZy9PfyITNqinA5Gx1sNf4VxMr-_z_VYLgVGBTixXkt9yGEz2pTcx_w755SgdALNPDgJRNHkPrwr5N79USkdvpJmiVU3wJGrw9-fnXM1uHovCn-oRhfqJ3GBNNlvs8BxAAgFsBCeXDAf4NtzMe0L4G-mB6jQiS5A21ICBZ_2UajlbBInGnGnvDM6XEL8Q8vQAgatj-vrlLZeqQ5_DWjAf7jxNXhBajcAUPCeKh3yjJG-y7r8JwZbQnQATasa3ZMIU3ply2-tX2ioKK0Xc8nNOatMv9EhcDeqLWrFFLbDF6yUyHO1Hjo8I4EDVNuDQgMXnNcIyB4jDQkeRC2nM4i2A8R7p4fueLlgLJgL8sSXuS4wYz.TykkHTZiQCpVlwE6zxd1bxqshyFJSoZh8EcAnY7nn9k";
const FOUND =
  "1.axpZLDc2sxXrIhssskNigQdGN2aQj_pBpCtRdyNt8ih8qgk3mT89-po_UQR06GfNUw2U01jMo4e4p-19eMMG_9A0NMt4nVba2yzPAWbxH3n4C5sA40K4MlDu1GShW9jVQ4NWeE7JQbsz8vH6HIHrZ5OywzkxmfaSfW4Qqpt2VMiDVwBR7tsLrE-bYG0_BRCf18Z6US0GUN7dGI0nqGw43rFyDZkJ";
const LATER = 4102444800000 - 60_000;

const bytes = (n: number, f: (i: number) => number) => Uint8Array.from({ length: n }, (_, i) => f(i));

describe("the join page speaks Platter's sealed protocol", () => {
  it("makes the same channels and seals what Platter opens", () => {
    // Platter's own test opens this exact text.
    const ch = P.channel(bytes(32, (i) => i + 1), "invite up");
    expect(ch.topic).toBe("37225933683c695694af276fab7bab6367d30117");
    const env: P.Envelope = { r: "g", f: "webnonce", c: 7, x: 4102444800000, m: { k: "hi", n: "webnonce", x: "AAAA", name: "Robin" } };
    const text = P.seal(ch, env, bytes(12, (i) => i));
    expect(text).toBe(
      "1.AAECAwQFBgcICQoLR7KivRQijvVb0wkha84pT9WqDaZnxAdbXSA5Tdo1eOYwzFDNUIX_JCMd40aAlKzWgqduWD5sPqotJVcDHM7jp4Zui-Hgknl6Xfi-p2Pe7dgqtsHtyJCIH4pz89cGSN0USQMC54VFeFxqcD3yUTGUIlaiRhRgvOgI",
    );
    expect(P.open(ch, text, LATER)).toEqual(env);
  });

  it("agrees the host's key and opens the welcome Platter sealed", () => {
    const seed = bytes(32, (i) => 100 + i);
    const keys = P.webKeys(bytes(32, (i) => (i * 7 + 3) & 255));
    expect(P.b64(keys.publicKey)).toBe("u1D_noKldM-_gg6X9g-5wUPsdBXPUU-M_Zjv9Z4FlhQ");
    const key = keys.finish(seed, P.unb64(HOST_PUBLIC)!)!;
    expect(P.b64(key)).toBe("voQFE5gGv_OqsGLRwQn8PaQvhieecRTqzKRygB5INxE");
    const welcome = JSON.parse(new TextDecoder().decode(P.openWith(key, P.welcomeAad("n1"), WELCOME)!)) as P.Welcome;
    expect(welcome).toMatchObject({ id: "0011223344556677", e: 0, host: { name: "Sam" }, srv: "abc" });
    // Another nonce, another key: nothing opens.
    expect(P.openWith(key, P.welcomeAad("n2"), WELCOME)).toBeNull();
    expect(keys.finish(seed, new Uint8Array(32))).toBeNull();
  });

  it("opens the host's broadcast only with its own tag, and its answers on its own channel", () => {
    const g = new Uint8Array(32).fill(5);
    const mine = P.guestChannels(g);
    const bcast = P.channel(new Uint8Array(32).fill(6), "broadcast");
    const env = P.open(bcast, STATE, LATER, mine.tag)!;
    expect(env.r).toBe("h");
    const st = env.m as P.SessionState & { k: string };
    expect(st).toMatchObject({ k: "state", t: "a", ts: { n: "Night Drive", a: "The Band" }, p: 30_000, pl: true, at: 1_700_000_000_000 });
    expect(st.q[0].by).toBe("0011223344556677");
    // Someone else's tag, or none: refused.
    expect(P.open(bcast, STATE, LATER, P.derive(new Uint8Array(32).fill(8), "guest tag"))).toBeNull();
    expect(P.open(bcast, STATE.split(".").slice(0, 2).join("."), LATER, mine.tag)).toBeNull();
    // Past its time: refused.
    expect(P.open(bcast, STATE, 4102444800000 + 1, mine.tag)).toBeNull();
    const found = P.open(mine.down, FOUND, LATER)!;
    expect(found.m).toEqual({ k: "found", q: "ni", r: [{ k: "a", s: { n: "Night Drive", a: "The Band", d: 200_000 } }] });
    // A changed byte doesn't open.
    expect(P.open(mine.down, FOUND.slice(0, -2) + (FOUND.endsWith("A") ? "BB" : "AA"), LATER)).toBeNull();
  });

  it("reads invites from the web link or the app link, and no relay but a secure public one", () => {
    const t: P.Token = { session: bytes(16, (i) => i), secret: bytes(16, (i) => 200 - i), expires: 1_900_000_000, relay: null };
    const text = P.tokenText(t);
    for (const link of [`https://silvercyclops999.github.io/platter/join/#${text}`, `platter://join/${text}`, text]) {
      const back = P.parseToken(link)!;
      expect(P.hex(back.session)).toBe(P.hex(t.session));
      expect(P.hex(back.secret)).toBe(P.hex(t.secret));
      expect(back.expires).toBe(1_900_000_000);
      expect(back.relay).toBeNull();
    }
    expect(P.parseToken(P.tokenText({ ...t, relay: "https://ntfy.example.org" }))!.relay).toBe("https://ntfy.example.org");
    expect(P.parseToken(P.tokenText({ ...t, relay: "http://10.0.0.5:8080" }))).toBeNull();
    expect(P.parseToken("#nonsense")).toBeNull();
    expect(P.parseToken("")).toBeNull();
  });

  it("works out where the host is from its clock when the clocks agree", () => {
    const st = { p: 10_000, d: 200_000, pl: true, at: 1_000_000 };
    // Arrived 300 ms after the stamp, read 2 s later.
    expect(P.hostSpot(st, 1_002_300, 1_000_300)).toBe(12_300);
    // A wrong clock (stamp a minute off): a quarter second at arrival.
    expect(P.hostSpot({ ...st, at: 940_000 }, 1_002_300, 1_000_300)).toBe(12_250);
    // Paused, and never past the end.
    expect(P.hostSpot({ ...st, pl: false }, 1_002_300, 1_000_300)).toBe(10_000);
    expect(P.hostSpot({ ...st, p: 199_000 }, 1_100_000, 1_000_300)).toBe(200_000);
  });
});
