import { useEffect, useState } from 'react';
import Link from 'next/link';

export async function getStaticProps() {
  return {
    props: { message: 'next-real items props', items: ['alpha', 'beta', 'gamma'] },
  };
}

export default function Items({ message, items }) {
  const [fetched, setFetched] = useState('');
  useEffect(() => {
    window.__nextRealHydrated = true;
    fetch('/api/items')
      .then((r) => r.json())
      .then((data) => {
        const list = (data.items || data || []).map((i) => i.name || i).join(',');
        setFetched(list);
        window.__nextRealFetched = list;
      })
      .catch((e) => setFetched('error:' + e.message));
  }, []);
  return (
    <main>
      <h1 id="next-real-heading">Next Real Items</h1>
      <nav>
        <Link href="/" id="next-real-nav-home">Home</Link>{' '}
        <Link href="/items" id="next-real-nav-items">Items</Link>{' '}
        <Link href="/about" id="next-real-nav-about">About</Link>
      </nav>
      <div id="next-real-view">{message}</div>
      <ul id="next-real-items">
        {items.map((item) => (
          <li key={item}>{item}</li>
        ))}
      </ul>
      <div id="next-real-fetched">{fetched}</div>
    </main>
  );
}
