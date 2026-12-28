import { useEffect, useState } from 'react';
import Link from 'next/link';

export async function getStaticProps() {
  return { props: { message: 'next-real home props' } };
}

export default function Home({ message }) {
  const [count, setCount] = useState(0);
  const [name, setName] = useState('');
  useEffect(() => {
    window.__nextRealHydrated = true;
    const h = document.getElementById('next-real-heading');
    if (h && !h.textContent.includes('hydrated')) {
      h.textContent += ' (hydrated)';
    }
  }, []);
  return (
    <main>
      <h1 id="next-real-heading">Next Real Home</h1>
      <nav>
        <Link href="/" id="next-real-nav-home">Home</Link>{' '}
        <Link href="/items" id="next-real-nav-items">Items</Link>{' '}
        <Link href="/about" id="next-real-nav-about">About</Link>
      </nav>
      <div id="next-real-view">{message}</div>
      <button id="next-real-counter" onClick={() => setCount(count + 1)}>
        Count: {count}
      </button>
      <input
        id="next-real-name"
        placeholder="name"
        value={name}
        onChange={(e) => setName(e.target.value)}
      />
      <div id="next-real-greeting">Hello, {name || 'stranger'}</div>
    </main>
  );
}
