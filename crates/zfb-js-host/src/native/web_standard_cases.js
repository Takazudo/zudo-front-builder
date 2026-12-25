// WHATWG URL, TextDecoder and structuredClone cases (#5216). Evaluated as one
// expression by Node 26 to write web_standard_cases.expected.json, and by the
// native host in the tests that compare against that file.
(() => {
  const out = {};
  const urlCases = [
    ["../x/./y", "https://example.com/a/b/c"],
    ["/a b", "https://example.com"],
    ["/日本?q=語", "https://example.com"],
    ["#h", "https://example.com/a?x=1"],
    ["https://EXAMPLE.com:443/x"],
    ["http://example.com:80/"],
    ["//cdn.example.com/s.js", "https://example.com/a"],
    ["?b=2", "https://example.com/a?x=1#f"],
    ["https://user:pa ss@example.com/"],
    ["https://example.com/%7Efoo/../bar"],
    ["file:///tmp/a%20b/c.txt"],
    ["https://日本.example/"],
    ["mailto:a@example.com"],
    ["https://example.com/a?b c#d e"],
  ];
  out.url = urlCases.map((c) => {
    try {
      return new URL(...c).href;
    } catch (e) {
      return "TypeError";
    }
  });
  out.invalid = [["https://"], ["/x"], ["x", "not a url"], ["http://exa mple.com"]].map((c) => {
    try {
      return new URL(...c).href;
    } catch (e) {
      return e.constructor.name;
    }
  });
  const set = (name, value) => {
    const u = new URL("https://a.example/a");
    u[name] = value;
    return u.href;
  };
  out.setters = [
    ["search", "q=日 本"],
    ["hash", "あ"],
    ["hostname", "b.example"],
    ["port", "8080"],
    ["pathname", "/x y"],
    ["protocol", "http"],
    ["username", "u"],
    ["host", "c.example:81"],
    ["search", ""],
    ["hash", ""],
  ].map(([n, v]) => set(n, v));
  const u = new URL("https://a.example/p?x=1&y=2");
  out.parts = ["origin", "protocol", "host", "hostname", "port", "pathname", "search", "hash"].map(
    (k) => u[k],
  );
  u.searchParams.append("z", "a b~!");
  out.afterAppend = u.href;
  u.search = "?k=v";
  out.paramsAfterSearch = u.searchParams.get("k");
  out.canParse = [URL.canParse("https://x"), URL.canParse("nope")];
  out.json = JSON.stringify({ u: new URL("https://x.example") });
  out.usp = new URLSearchParams({ a: "x y!'()~*", b: "日" }).toString();
  const dec = (label, bytes, opts) => {
    try {
      // oxlint-disable-next-line typescript/no-misused-spread -- compares code points
      return [...new TextDecoder(label, opts).decode(new Uint8Array(bytes))].map((c) =>
        c.codePointAt(0),
      );
    } catch (e) {
      return e.constructor.name;
    }
  };
  out.decode = [
    ["utf-8", [0xef, 0xbb, 0xbf, 0x41]],
    ["utf-8", [0xef, 0xbb, 0xbf, 0x41], { ignoreBOM: true }],
    ["utf-8", [0xc3, 0x28]],
    ["utf-8", [0xc3, 0x28], { fatal: true }],
    ["utf-16le", [0x41, 0x00, 0x42, 0x30]],
    ["utf-16be", [0x30, 0x42]],
    ["shift_jis", [0x82, 0xa0]],
    ["euc-jp", [0xa4, 0xa2]],
    ["windows-1252", [0x80]],
    ["latin1", [0xe9]],
    ["utf-16le", [0x00, 0xd8]],
  ].map((c) => dec(...c));
  out.names = ["UTF8", " Shift_JIS ", "latin1", "utf-16", "sjis"].map(
    (l) => new TextDecoder(l).encoding,
  );
  out.badLabel = (() => {
    try {
      new TextDecoder("nope");
    } catch (e) {
      return e.constructor.name;
    }
  })();
  out.replacementLabel = (() => {
    try {
      new TextDecoder("iso-2022-kr");
      return "ok";
    } catch (e) {
      return e.constructor.name;
    }
  })();
  const buf = new Uint8Array([0x78, 0x41, 0x42, 0x79]);
  out.dataView = new TextDecoder().decode(new DataView(buf.buffer, 1, 2));
  const td = new TextDecoder();
  out.stream =
    td.decode(new Uint8Array([0xe6, 0x97]), { stream: true }) +
    "|" +
    td.decode(new Uint8Array([0xa5]));
  const sj = new TextDecoder("shift_jis");
  out.streamSjis =
    sj.decode(new Uint8Array([0x82]), { stream: true }) + "|" + sj.decode(new Uint8Array([0xa0]));
  const tail = new TextDecoder();
  out.streamFlushTail =
    tail.decode(new Uint8Array([0xe6]), { stream: true }).length +
    "|" +
    // oxlint-disable-next-line typescript/no-misused-spread -- compares code points
    [...tail.decode()].map((c) => c.codePointAt(0));
  const m = structuredClone(
    new Map([
      ["a", new Set([1, 2])],
      ["d", new Date(0)],
    ]),
  );
  out.clone = [
    m instanceof Map,
    m.get("a") instanceof Set,
    [...m.get("a")],
    m.get("d") instanceof Date,
    m.get("d").getTime(),
  ];
  const cyc = { n: 1 };
  cyc.self = cyc;
  const cc = structuredClone(cyc);
  out.cycle = cc.self === cc && cc !== cyc;
  out.regexp = String(structuredClone(/a+/gi));
  out.fnThrows = (() => {
    try {
      structuredClone(() => 1);
      return "ok";
    } catch (e) {
      return e.name;
    }
  })();
  const view = new Uint16Array([1, 2, 3]).subarray(1);
  const viewClone = structuredClone(view);
  out.typedArray = [
    viewClone instanceof Uint16Array,
    Array.from(viewClone),
    viewClone.byteOffset,
    viewClone.buffer.byteLength,
    viewClone.buffer !== view.buffer,
  ];
  const error = new RangeError("bad", { cause: "why" });
  const errorClone = structuredClone(error);
  out.error = [
    errorClone instanceof RangeError,
    errorClone.name,
    errorClone.message,
    errorClone.cause,
    errorClone !== error,
  ];
  return out;
})();
