// The rustic.* extension API, installed in each extension context (ADR 0100).
// This file is evaluated as one expression: a function of the context's
// role and extension ID that defines `rustic` on the global object and
// returns the bridge the host uses. The bridge keeps no authority: every
// call is a request the browser checks against its own record of this
// context (extension, tab, frame, permissions), never against what this
// code claims.
(function (role, extensionId, extensionOrigin) {
  'use strict';
  const MAX_OUTBOX = 4096;
  const outbox = [];
  const pending = new Map();
  const events = new Map();
  const webRequestListeners = new Map();
  const ports = new Map();
  let nextCall = 1;
  let nextListener = 1;
  let lastError;

  function post(message) {
    if (outbox.length >= MAX_OUTBOX) {
      throw new Error('too many pending extension calls');
    }
    outbox.push(JSON.stringify(message));
  }

  function request(method, args) {
    const callId = nextCall++;
    return new Promise(function (resolve, reject) {
      pending.set(callId, { resolve: resolve, reject: reject });
      post({ type: 'call', callId: callId, method: method, args: args });
    });
  }

  // A method that returns a promise, or calls a trailing callback with
  // runtime.lastError set on failure (MV2 callback style).
  function method(name) {
    return function () {
      const args = Array.prototype.slice.call(arguments);
      let callback;
      if (args.length > 0 && typeof args[args.length - 1] === 'function') {
        callback = args.pop();
      }
      const promise = request(name, args);
      if (!callback) {
        return promise;
      }
      promise.then(function (result) {
        callback(result);
      }, function (error) {
        lastError = { message: String(error && error.message || error) };
        try {
          callback();
        } finally {
          lastError = undefined;
        }
      });
      return undefined;
    };
  }

  function event(name) {
    const listeners = [];
    events.set(name, listeners);
    return Object.freeze({
      addListener: function (listener) {
        if (typeof listener !== 'function') {
          throw new TypeError('listener must be a function');
        }
        if (listeners.indexOf(listener) < 0) {
          listeners.push(listener);
        }
      },
      removeListener: function (listener) {
        const index = listeners.indexOf(listener);
        if (index >= 0) {
          listeners.splice(index, 1);
        }
      },
      hasListener: function (listener) {
        return listeners.indexOf(listener) >= 0;
      },
      hasListeners: function () {
        return listeners.length > 0;
      },
    });
  }

  function fire(name, args) {
    const listeners = events.get(name);
    const results = [];
    if (!listeners) {
      return results;
    }
    for (const listener of listeners.slice()) {
      results.push(listener.apply(undefined, args));
    }
    return results;
  }

  function webRequestEvent(name) {
    return Object.freeze({
      addListener: function (listener, filter, extraInfoSpec) {
        if (typeof listener !== 'function') {
          throw new TypeError('listener must be a function');
        }
        const id = nextListener++;
        webRequestListeners.set(id, listener);
        post({
          type: 'addListener',
          event: name,
          listener: id,
          filter: filter,
          extra: Array.isArray(extraInfoSpec) ? extraInfoSpec : [],
        });
      },
      removeListener: function (listener) {
        for (const [id, candidate] of webRequestListeners) {
          if (candidate === listener) {
            webRequestListeners.delete(id);
            post({ type: 'removeListener', listener: id });
          }
        }
      },
      hasListener: function (listener) {
        for (const candidate of webRequestListeners.values()) {
          if (candidate === listener) {
            return true;
          }
        }
        return false;
      },
    });
  }

  function makePort(id, name, sender) {
    const queued = [];
    const port = {
      name: name,
      sender: sender,
      onMessage: event('port:' + id + ':message'),
      onDisconnect: event('port:' + id + ':disconnect'),
      postMessage: function (message) {
        const payload = JSON.stringify(message === undefined ? null : message);
        if (state.id === null) {
          queued.push(payload);
        } else if (state.open) {
          post({ type: 'portPost', port: state.id, payload: payload });
        } else {
          throw new Error('Attempting to use a disconnected port object');
        }
      },
      disconnect: function () {
        if (state.open && state.id !== null) {
          post({ type: 'portDisconnect', port: state.id });
        }
        state.open = false;
      },
    };
    const state = { id: id, open: true, port: port, queued: queued, local: name };
    return state;
  }

  function bindPort(state, id) {
    state.id = id;
    ports.set(id, state);
    events.set('port:' + id + ':message', events.get('port:null:message') || []);
    for (const payload of state.queued.splice(0)) {
      post({ type: 'portPost', port: id, payload: payload });
    }
  }

  function connect(target, info) {
    const name = info && typeof info.name === 'string' ? info.name : '';
    const state = makePort(null, name, undefined);
    const messageListeners = events.get('port:null:message');
    const disconnectListeners = events.get('port:null:disconnect');
    request('connect', [target, name]).then(function (id) {
      state.id = id;
      ports.set(id, state);
      events.set('port:' + id + ':message', messageListeners);
      events.set('port:' + id + ':disconnect', disconnectListeners);
      for (const payload of state.queued.splice(0)) {
        post({ type: 'portPost', port: id, payload: payload });
      }
    }, function () {
      state.open = false;
      fire('port:null:disconnect', [state.port]);
    });
    return state.port;
  }

  const runtime = {
    id: extensionId,
    get lastError() {
      return lastError;
    },
    getURL: function (path) {
      return extensionOrigin + '/' + String(path).replace(/^\/+/, '');
    },
    getManifest: method('runtime.getManifest'),
    sendMessage: function () {
      const args = Array.prototype.slice.call(arguments);
      let callback;
      if (args.length > 0 && typeof args[args.length - 1] === 'function') {
        callback = args.pop();
      }
      let target = null;
      let message = args[0];
      if (args.length >= 2 && typeof args[0] === 'string') {
        target = args[0];
        message = args[1];
      }
      const payload = JSON.stringify(message === undefined ? null : message);
      const promise = request('runtime.sendMessage', [target, payload]);
      if (!callback) {
        return promise;
      }
      promise.then(function (reply) {
        callback(reply);
      }, function (error) {
        lastError = { message: String(error && error.message || error) };
        try {
          callback();
        } finally {
          lastError = undefined;
        }
      });
      return undefined;
    },
    connect: function (a, b) {
      return connect(typeof a === 'string' ? { extension: a } : { runtime: true },
        typeof a === 'string' ? b : a);
    },
    onMessage: event('runtime.onMessage'),
    onConnect: event('runtime.onConnect'),
    onInstalled: event('runtime.onInstalled'),
    onStartup: event('runtime.onStartup'),
    onSuspend: event('runtime.onSuspend'),
  };

  const storage = {
    local: {
      get: method('storage.local.get'),
      set: method('storage.local.set'),
      remove: method('storage.local.remove'),
      clear: method('storage.local.clear'),
      getBytesInUse: method('storage.local.getBytesInUse'),
    },
    onChanged: event('storage.onChanged'),
  };

  const api = { runtime: runtime, storage: storage, extension: { getURL: runtime.getURL } };

  if (role !== 'content') {
    api.tabs = {
      sendMessage: function (tabId, message, options, callback) {
        if (typeof options === 'function') {
          callback = options;
          options = undefined;
        }
        const payload = JSON.stringify(message === undefined ? null : message);
        const frame = options && typeof options.frameId === 'number' ? options.frameId : null;
        const promise = request('tabs.sendMessage', [tabId, frame, payload]);
        if (!callback) {
          return promise;
        }
        promise.then(function (reply) {
          callback(reply);
        }, function (error) {
          lastError = { message: String(error && error.message || error) };
          try {
            callback();
          } finally {
            lastError = undefined;
          }
        });
        return undefined;
      },
      connect: function (tabId, info) {
        return connect({ tab: tabId, frame: info && info.frameId }, info);
      },
      query: method('tabs.query'),
    };
    api.webRequest = {
      onBeforeRequest: webRequestEvent('onBeforeRequest'),
      onBeforeSendHeaders: webRequestEvent('onBeforeSendHeaders'),
      onSendHeaders: webRequestEvent('onSendHeaders'),
      onHeadersReceived: webRequestEvent('onHeadersReceived'),
      onAuthRequired: webRequestEvent('onAuthRequired'),
      onBeforeRedirect: webRequestEvent('onBeforeRedirect'),
      onResponseStarted: webRequestEvent('onResponseStarted'),
      onCompleted: webRequestEvent('onCompleted'),
      onErrorOccurred: webRequestEvent('onErrorOccurred'),
      handlerBehaviorChanged: method('webRequest.handlerBehaviorChanged'),
    };
    const action = function (kind) {
      return {
        setTitle: method(kind + '.setTitle'),
        setBadgeText: method(kind + '.setBadgeText'),
        setBadgeBackgroundColor: method(kind + '.setBadgeBackgroundColor'),
        setPopup: method(kind + '.setPopup'),
        enable: method(kind + '.enable'),
        disable: method(kind + '.disable'),
        show: method(kind + '.enable'),
        hide: method(kind + '.disable'),
        getTitle: method(kind + '.getTitle'),
        getBadgeText: method(kind + '.getBadgeText'),
        onClicked: event(kind + '.onClicked'),
      };
    };
    api.browserAction = action('browserAction');
    api.pageAction = action('pageAction');
    api.permissions = {
      contains: method('permissions.contains'),
      getAll: method('permissions.getAll'),
      request: method('permissions.request'),
      remove: method('permissions.remove'),
      onAdded: event('permissions.onAdded'),
      onRemoved: event('permissions.onRemoved'),
    };
    api.alarms = {
      create: method('alarms.create'),
      clear: method('alarms.clear'),
      onAlarm: event('alarms.onAlarm'),
    };
    api.runtime.openOptionsPage = method('runtime.openOptionsPage');
  }

  Object.defineProperty(globalThis, 'rustic', {
    value: api,
    writable: false,
    enumerable: false,
    configurable: false,
  });

  function dispatch(text) {
    const message = JSON.parse(text);
    switch (message.type) {
      case 'response': {
        const call = pending.get(message.callId);
        if (!call) {
          return 'null';
        }
        pending.delete(message.callId);
        if (typeof message.error === 'string') {
          call.reject(new Error(message.error));
        } else {
          call.resolve(message.result === null ? undefined : message.result);
        }
        return 'null';
      }
      case 'message': {
        let responded = false;
        const sendResponse = function (value) {
          if (!responded) {
            responded = true;
            post({
              type: 'reply',
              replyId: message.replyId,
              payload: JSON.stringify(value === undefined ? null : value),
            });
          }
        };
        const payload = JSON.parse(message.payload);
        let keep = false;
        for (const result of fire('runtime.onMessage', [payload, message.sender, sendResponse])) {
          if (result === true) {
            keep = true;
          } else if (result && typeof result.then === 'function') {
            keep = true;
            result.then(sendResponse, function () { sendResponse(undefined); });
          }
        }
        if (!responded && !keep) {
          responded = true;
          post({ type: 'reply', replyId: message.replyId, payload: null });
        }
        return 'null';
      }
      case 'webRequest': {
        const listener = webRequestListeners.get(message.listener);
        if (!listener) {
          return 'null';
        }
        const result = listener(message.details);
        return JSON.stringify(result === undefined ? null : result);
      }
      case 'event':
        fire(message.name, message.args);
        return 'null';
      case 'connect': {
        const state = makePort(message.port, message.name, message.sender);
        ports.set(message.port, state);
        fire('runtime.onConnect', [state.port]);
        return 'null';
      }
      case 'portMessage': {
        const state = ports.get(message.port);
        if (state && state.open) {
          fire('port:' + message.port + ':message', [JSON.parse(message.payload), state.port]);
        }
        return 'null';
      }
      case 'portDisconnect': {
        const state = ports.get(message.port);
        if (state) {
          state.open = false;
          ports.delete(message.port);
          fire('port:' + message.port + ':disconnect', [state.port]);
        }
        return 'null';
      }
      default:
        throw new TypeError('unknown extension host message');
    }
  }

  function drain() {
    const text = '[' + outbox.join(',') + ']';
    outbox.length = 0;
    return text;
  }

  return Object.freeze({ dispatch: dispatch, drain: drain });
})
