const nyx = (() => {
    const root = Object.create(null);
    const exact = Object.create(null);
    const array = Array.isArray;
    const send = (name, args) => {
        if (!args || typeof args !== "object" || array(args))
            throw new TypeError("Tool arguments must be an object");
        return request(name, args);
    };
    for (const [name, service, operation] of bindings) {
        const invoke = args => send(name, args);
        exact[name] = invoke;
        if (service !== null) {
            const group = root[service] ??= Object.create(null);
            group[operation] = invoke;
        }
    }
    for (const group of Object.values(root)) Object.freeze(group);
    Object.freeze(exact);
    root.call = (name, args) => {
        if (typeof name === "string" && (name.startsWith("nyx__") || name.startsWith("nyxid__")))
            throw new TypeError("Programs reach only connected service tools, so call nyx__ and nyxid__ tools directly.");
        if (typeof name !== "string" || !exact[name])
            throw new TypeError("Unknown tool: " + name);
        return exact[name](args);
    };
    return Object.freeze(root);
})();
