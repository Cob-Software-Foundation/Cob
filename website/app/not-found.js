import Link from "next/link";

export const metadata = { title: "Not found" };

export default function NotFound() {
  return (
    <div className="wrap page">
      <h1>That kernel burned.</h1>
      <p className="lede">There is no page here.</p>
      <Link href="/" className="btn">Back home</Link>
    </div>
  );
}
