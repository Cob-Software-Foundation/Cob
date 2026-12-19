export const metadata = { title: "About" };

export default function About() {
  return (
    <div className="wrap page prose">
      <h1>Built for the last mile of a small program</h1>
      <p className="lede">Cob is for the programs that do not need a framework: a script you want to run today and hand someone as a real binary tomorrow.</p>
      <h2>Why Cob</h2>
      <p>Small utility scripts usually get stuck between two bad choices: an interpreted language that is quick to write but needs a runtime everywhere, or a systems language that is quick to run but slow to write. Cob closes that gap with Python-style indentation for the part you write quickly and a real path to a standalone binary for the part you ship.</p>
      <p>That is why the toolchain is three single-purpose tools. <code>cob_interp</code> runs a program while you write it, <code>popcorn_comp</code> turns the same bytecode into a native executable, and <code>farmer</code> fetches libraries other people wrote.</p>
      <h2>A real compiler underneath</h2>
      <p>Since v0.0.3, <code>popcorn_comp</code> transpiles to plain C and runs <a href="https://ziglang.org/">Zig</a>'s <code>zig cc</code>. Zig bundles libc for nearly every target, so cross-compiling is one flag. Every release ships Zig next to <code>popcorn_comp</code>, so a downloaded Cob compiles with nothing else installed.</p>
    </div>
  );
}
