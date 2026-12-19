import Link from "next/link";
import Terminal from "../components/Terminal";
import { VERSION, DOCS } from "../lib";

const TOOLS = [
  ["cob_interp file.cob", "Run it", "Interprets a .cob file straight away. A .strawberry bytecode cache makes repeat runs boot fast, and no file opens a REPL."],
  ["popcorn_comp file.strawberry -o out", "Ship it", "Transpiles to C and builds a standalone native binary with Zig, standard library included. Cross-compile with CobOS and CobArch."],
  ["farmer harvest name", "Grow it", "Installs a .cob library from the package registry, zip-slip protected, ready to shuck into your program."],
];
const LIBS = [
  ["porch", "porch_ask, porch_ask_int", "talk to whoever is at the keyboard"],
  ["cornmath", "husk_abs, ear_max, stalk_pow", "numbers"],
  ["kernels", "kernel_upper, kernel_slice, kernel_find", "text, kernel by kernel"],
  ["almanac", "", "time and dates"],
  ["granary", "", "files"],
  ["pantry", "", "SQLite databases"],
  ["bushel", "", "lists"],
  ["furrow", "", "arrays"],
];

export default function Home() {
  return (
    <>
      <section className="hero">
        <div>
          <p className="tag">v{VERSION} release candidate</p>
          <h1>Small scripts.<br />Real binaries.</h1>
          <p className="lede">
            Cob is a corn-themed language that boots fast, compiles to a standalone native
            binary, and stays out of your way.
          </p>
          <p className="row">
            <Link href="/download" className="btn">Download Cob</Link>
            <a href={DOCS} className="btn ghost">Read the docs</a>
          </p>
        </div>
        <Terminal />
      </section>

      <section className="wrap">
        <h2>One toolchain, three jobs</h2>
        <div className="tools">
          {TOOLS.map(([cmd, name, text]) => (
            <article key={name}>
              <h3>{name}</h3>
              <code>{cmd}</code>
              <p>{text}</p>
            </article>
          ))}
        </div>
      </section>

      <section className="wrap">
        <h2>A standard library that stays in theme</h2>
        <p className="sub">Every module is a real shared library you load with <code>shuck</code>.</p>
        <dl className="libs">
          {LIBS.map(([m, fns, what]) => (
            <div key={m}>
              <dt>shuck {m}</dt>
              <dd>{what}{fns && <small>{fns}</small>}</dd>
            </div>
          ))}
        </dl>
      </section>
    </>
  );
}
