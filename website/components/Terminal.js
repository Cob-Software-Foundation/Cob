"use client";
import { useEffect, useState } from "react";

const CODE = ["set x = 5", "while x > 0:", '    pop("counting down")', "    set x = x - 1", 'pop("liftoff")'];
const OUT = [...Array(5).fill("counting down"), "liftoff"];

// The one animated moment on the site: the program types itself, then runs and
// every output line pops in. Reduced motion shows the finished state.
export default function Terminal() {
  const [n, setN] = useState(0);
  const [o, setO] = useState(0);
  useEffect(() => {
    if (matchMedia("(prefers-reduced-motion: reduce)").matches) { setN(CODE.length); setO(OUT.length); return; }
    let i = 0, t;
    const step = () => {
      if (i < CODE.length) { setN(++i); t = setTimeout(step, 380); }
      else if (i < CODE.length + OUT.length) { setO(i - CODE.length + 1); i++; t = setTimeout(step, 260); }
    };
    t = setTimeout(step, 600);
    return () => clearTimeout(t);
  }, []);
  return (
    <div className="term" role="img" aria-label="countdown.cob printing counting down five times, then liftoff">
      <div className="term-bar"><i /><i /><i /><span>countdown.cob</span></div>
      <pre>{CODE.slice(0, n).map((l, k) => <div key={k}>{l}</div>)}</pre>
      {n === CODE.length && <div className="cmd">$ cob_interp countdown.cob</div>}
      <ul className="out">{OUT.slice(0, o).map((l, k) => <li key={k} className={l === "liftoff" ? "go" : ""}>{l}</li>)}</ul>
    </div>
  );
}
