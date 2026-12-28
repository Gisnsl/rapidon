// K2 real React fixture: actual React 18.3.1 + ReactDOM 18.3.1
// (vendored UMD production builds in this directory, MIT licensed,
// served locally by tests/testserver/server.py — no CDN at test
// time). Written with React.createElement so no JSX build step is
// needed; hooks, controlled input, client routing and fetch are the
// real React runtime behaviours under test.
(function () {
  'use strict';
  var e = React.createElement;
  var useState = React.useState;
  var useEffect = React.useEffect;

  function App() {
    var countState = useState(0);
    var count = countState[0], setCount = countState[1];
    var nameState = useState('');
    var name = nameState[0], setName = nameState[1];
    var routeState = useState(location.pathname);
    var route = routeState[0], setRoute = routeState[1];
    var itemsState = useState(null);
    var items = itemsState[0], setItems = itemsState[1];

    useEffect(function () {
      window.__reactRealHydrated = true;
      window.__reactRealVersion = React.version;
    }, []);

    useEffect(function () {
      if (route === '/react-real/items' && items === null) {
        fetch('/api/items')
          .then(function (r) { return r.json(); })
          .then(function (data) {
            var list = (data.items || []).map(function (i) {
              return i.name || i;
            });
            setItems(list);
            window.__reactRealFetched = list.join(',');
          });
      }
    }, [route]);

    function nav(path) {
      return function (ev) {
        ev.preventDefault();
        history.pushState({}, '', path);
        setRoute(path);
      };
    }

    var view;
    if (route === '/react-real/items') {
      view = e('div', { id: 'react-real-view' },
        'items view: ' + (items ? items.join(',') : 'loading'));
    } else if (route === '/react-real/about') {
      view = e('div', { id: 'react-real-view' }, 'about view');
    } else {
      view = e('div', { id: 'react-real-view' }, 'home view');
    }

    return e('main', null,
      e('h1', { id: 'react-real-heading' }, 'React Real App'),
      e('nav', null,
        e('a', { href: '/react-real', id: 'react-real-nav-home',
                 onClick: nav('/react-real') }, 'Home'), ' ',
        e('a', { href: '/react-real/items', id: 'react-real-nav-items',
                 onClick: nav('/react-real/items') }, 'Items'), ' ',
        e('a', { href: '/react-real/about', id: 'react-real-nav-about',
                 onClick: nav('/react-real/about') }, 'About')),
      view,
      e('button', {
        id: 'react-real-counter',
        onClick: function () { setCount(count + 1); },
      }, 'Count: ' + count),
      e('input', {
        id: 'react-real-name',
        placeholder: 'name',
        value: name,
        onChange: function (ev) { setName(ev.target.value); },
      }),
      e('div', { id: 'react-real-greeting' },
        'Hello, ' + (name || 'stranger')));
  }

  var root = ReactDOM.createRoot(document.getElementById('root'));
  root.render(e(App));
})();
