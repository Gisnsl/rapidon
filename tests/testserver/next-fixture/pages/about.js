import { useEffect } from 'react';
import Link from 'next/link';

export async function getStaticProps() {
  return { props: { message: 'next-real about props' } };
}

export default function About({ message }) {
  useEffect(() => {
    window.__nextRealHydrated = true;
  }, []);
  return (
    <main>
      <h1 id="next-real-heading">Next Real About</h1>
      <nav>
        <Link href="/" id="next-real-nav-home">Home</Link>{' '}
        <Link href="/items" id="next-real-nav-items">Items</Link>{' '}
        <Link href="/about" id="next-real-nav-about">About</Link>
      </nav>
      <div id="next-real-view">{message}</div>
    </main>
  );
}
