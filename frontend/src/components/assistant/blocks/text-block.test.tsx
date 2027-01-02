import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { HostedConnectContext } from "@/lib/assistant/hosted-connect-link";
import { TextBlock } from "./text-block";

describe("TextBlock", () => {
  it("renders the Chinese reply's punctuation-adjacent bold text", () => {
    const { container } = render(<TextBlock text={'**这块先去掉，别急着吃。**照片无法确认整颗是否安全；\n\n从照片看，**更像木瓜自身长出的异常肉质组织，俗称“胎木瓜”或“瓜中瓜”**。'} />);
    expect(container.querySelectorAll("strong")).toHaveLength(2);
    expect(screen.getByText("这块先去掉，别急着吃。").tagName).toBe("STRONG");
    expect(container.textContent).not.toContain("**");
  });

  it("keeps escaped CJK markers, code and malformed emphasis literal", () => {
    const literal = "**这块先去掉，别急着吃。**照片";
    const { container } = render(<TextBlock text={[
      "\\*\\*这块先去掉，别急着吃。\\*\\*照片",
      `\`${literal}\``,
      `\`\`\`text\n${literal}\n\`\`\``,
      "**未闭合。照片",
      "**plain.**word",
    ].join("\n\n")} />);
    expect(container.querySelector("strong")).toBeNull();
    expect(container.querySelectorAll("code")).toHaveLength(2);
    for (const code of container.querySelectorAll("code")) expect(code.textContent).toContain(literal);
    expect(container.textContent).toContain("**未闭合。照片");
    expect(container.textContent).toContain("**plain.**word");
    expect(container.querySelector("p")?.textContent).toBe(literal);
  });

  it("renders the supported markdown subset", () => {
    render(
      <TextBlock text={"**Scoped** and *brokered* with `charges:read`."} />,
    );

    expect(screen.getByText("Scoped").tagName).toBe("STRONG");
    expect(screen.getByText("brokered").tagName).toBe("EM");
    expect(screen.getByText("charges:read").tagName).toBe("CODE");
  });

  it("renders a whole NyxID page in inline code as the usual chat link", () => {
    const page = `${window.location.origin}/channel-bots`;
    const setup = "/channel-bots/connect/demo?label=Helper&extra=ignored";
    render(<TextBlock text={`打开 \`${page}\` 或 \`${setup}\``} />);
    const link = screen.getByRole("link", { name: page });
    expect(link).toHaveAttribute("href", page);
    expect(link).not.toHaveAttribute("target");
    expect(screen.getByRole("link", { name: setup })).toHaveAttribute(
      "href", `${window.location.origin}/channel-bots/connect/demo?label=Helper`,
    );
  });

  it("uses the hosted action for inline connect URLs until reply buttons arrive", () => {
    const path = "/connect/nyx_clk_example";
    const reply = <TextBlock text={`\`${path}\``} />;
    const { rerender, container } = render(reply);
    expect(screen.getByRole("link", { name: "Connect service" })).toHaveAttribute(
      "href", window.location.origin + path,
    );
    rerender(<HostedConnectContext value>{reply}</HostedConnectContext>);
    expect(screen.queryByRole("link")).toBeNull();
    expect(container).not.toHaveTextContent(path);
  });

  it("keeps other code literal and respects existing link labels", () => {
    const page = `${window.location.origin}/channel-bots`;
    const snippets = [
      "https://example.com/channel-bots",
      `${window.location.origin}/api/v1/webhooks/example`,
      `${page}#section`,
      `open ${page}`,
      `${page}/connect/demo?label=Helper more text`,
      "channel-bots",
    ];
    const text = [
      snippets.map((value) => `\`${value}\``).join(" "),
      `[\`${page}\`](https://example.com/help)`,
      `[\`${page}\`][help]\n\n[help]: https://example.com/help`,
      `\`\`\`\n${page}\n\`\`\``,
      `\`\`\`text\n${page}\n\`\`\``,
    ].join("\n\n");
    const { container } = render(<TextBlock text={text} />);
    expect([...container.querySelectorAll("code")].map((el) => el.textContent?.trim()))
      .toEqual([...snippets, page, page, page, page]);
    expect([...container.querySelectorAll("a")].map((el) => el.href))
      .toEqual(["https://example.com/help", "https://example.com/help"]);
  });

  it("keeps raw HTML inert and never renders remote images", () => {
    const { container } = render(
      <TextBlock
        text={
          '<script>alert("x")</script>\n![remote](https://example.com/pixel.png)'
        }
      />,
    );

    expect(container.querySelector("script")).not.toBeInTheDocument();
    expect(container.querySelector("img")).not.toBeInTheDocument();
    expect(container).toHaveTextContent('<script>alert("x")</script>');
    expect(screen.getByRole("link", { name: "remote" })).toHaveAttribute(
      "href",
      "https://example.com/pixel.png",
    );
  });

  it("allows only https and mailto links with safe rel attributes", () => {
    render(
      <TextBlock
        text={[
          "[Secure](https://nyxid.dev)",
          "[Email](mailto:security@nyxid.dev)",
          "[Plain HTTP](http://nyxid.dev)",
          "[Script](javascript:alert(1))",
        ].join(" ")}
      />,
    );

    expect(screen.getByRole("link", { name: "Secure" })).toHaveAttribute(
      "rel",
      "noopener noreferrer",
    );
    expect(screen.getByRole("link", { name: "Email" })).toHaveAttribute(
      "href",
      "mailto:security@nyxid.dev",
    );
    expect(
      screen.queryByRole("link", { name: "Plain HTTP" }),
    ).not.toBeInTheDocument();
    expect(
      screen.queryByRole("link", { name: "Script" }),
    ).not.toBeInTheDocument();
  });

  it("keeps same-origin channel setup links and removes unsupported query data", () => {
    render(
      <TextBlock
        text={`[Set up Telegram](${window.location.origin}/channel-bots/connect/telegram?label=Helper&bot_token=secret)`}
      />,
    );

    expect(
      screen.getByRole("link", { name: "Set up Telegram" }),
    ).toHaveAttribute(
      "href",
      `${window.location.origin}/channel-bots/connect/telegram?label=Helper`,
    );
  });

  it("preserves the validated return target on server-generated setup links", () => {
    const returnTo = `nyxa-${"a".repeat(32)}`;
    render(
      <TextBlock
        text={`[Set up Telegram](${window.location.origin}/channel-bots/connect/telegram?label=Helper&return_to=${returnTo})`}
      />,
    );
    expect(screen.getByRole("link", { name: "Set up Telegram" })).toHaveAttribute(
      "href",
      `${window.location.origin}/channel-bots/connect/telegram?label=Helper&return_to=${returnTo}`,
    );
  });

  it.each([
    `return_to=nyxa-${"a".repeat(32)}&return_to=nyxa-${"b".repeat(32)}`,
    `return_to=nyxg-${"a".repeat(32)}&return_to=nyxg-${"b".repeat(32)}`,
    `return_to=nyxa-${"a".repeat(32)}&%72eturn_to=nyxg-${"b".repeat(32)}`,
    `%72eturn_to=nyxa-${"a".repeat(32)}`,
    `return_to=%6eyxa-${"a".repeat(32)}`,
    `return_to=%20nyxa-${"a".repeat(32)}%20`,
  ])("drops noncanonical return targets from rendered links: %s", (query) => {
    render(<TextBlock text={`[Set up Telegram](${window.location.origin}/channel-bots/connect/telegram?label=Helper&${query})`} />);
    expect(screen.getByRole("link", { name: "Set up Telegram" })).toHaveAttribute("href", `${window.location.origin}/channel-bots/connect/telegram?label=Helper`);
  });

  it("accepts allowed schemes case-insensitively and keeps fragments local", () => {
    render(
      <TextBlock
        text={"[Secure](HTTPS://nyxid.dev) [Footnote](#fn-1)"}
      />,
    );

    expect(screen.getByRole("link", { name: "Secure" })).toHaveAttribute(
      "href",
      "HTTPS://nyxid.dev",
    );
    expect(screen.getByRole("link", { name: "Footnote" })).toHaveAttribute(
      "href",
      "#fn-1",
    );
    expect(screen.getByRole("link", { name: "Footnote" })).not.toHaveAttribute(
      "target",
    );
  });

  it("renders GFM tables and strikethrough", () => {
    const { container } = render(
      <TextBlock
        text={[
          "| Service | Scope |",
          "| :--- | ---: |",
          "| Stripe | ~~write~~ read |",
        ].join("\n")}
      />,
    );

    expect(
      screen.getByRole("columnheader", { name: "Service" }),
    ).toBeInTheDocument();
    expect(screen.getByRole("cell", { name: "Stripe" })).toBeInTheDocument();
    expect(screen.getByRole("columnheader", { name: "Service" })).toHaveStyle({
      textAlign: "left",
    });
    expect(screen.getByRole("columnheader", { name: "Scope" })).toHaveStyle({
      textAlign: "right",
    });
    expect(screen.getByText("write").tagName).toBe("DEL");
    expect(container.querySelector("table")).toBeInTheDocument();
  });

  it("renders task-list checkboxes as disabled controls", () => {
    render(<TextBlock text={"- [x] Brokered\n- [ ] Pending"} />);

    const checkboxes = screen.getAllByRole("checkbox");
    expect(checkboxes).toHaveLength(2);
    expect(checkboxes[0]).toBeChecked();
    expect(checkboxes[0]).toBeDisabled();
    expect(checkboxes[1]).not.toBeChecked();
    expect(checkboxes[1]).toBeDisabled();
  });

  it("autolinks only allowed GFM URL protocols", () => {
    render(
      <TextBlock
        text={"Open https://nyxid.dev or http://unsafe.example now."}
      />,
    );

    expect(
      screen.getByRole("link", { name: "https://nyxid.dev" }),
    ).toHaveAttribute("href", "https://nyxid.dev");
    expect(
      screen.queryByRole("link", { name: "http://unsafe.example" }),
    ).not.toBeInTheDocument();
    expect(screen.getByText(/http:\/\/unsafe\.example/)).toBeInTheDocument();
  });

  it("renders CommonMark angle autolinks through the same URL policy", () => {
    render(<TextBlock text={"<https://nyxid.dev/security>"} />);

    expect(
      screen.getByRole("link", { name: "https://nyxid.dev/security" }),
    ).toHaveAttribute("href", "https://nyxid.dev/security");
  });

  it("preserves angle brackets inside fenced and inline code", () => {
    const { container } = render(
      <TextBlock
        text={[
          "```tsx",
          "const scopes: Vec<String> = source;",
          "```",
          "",
          "`Bearer <TOKEN>`",
        ].join("\n")}
      />,
    );

    const code = container.querySelectorAll("code");
    expect(code[0]).toHaveTextContent("Vec<String>");
    expect(code[1]).toHaveTextContent("Bearer <TOKEN>");
    expect(code[0]?.textContent).not.toContain("&lt;");
    expect(code[1]?.textContent).not.toContain("&lt;");
  });

  it("restores blockquotes while keeping opening angle brackets literal", () => {
    const { container } = render(
      <TextBlock text={"> Brokered quote\n\nVec<String> and <NotATag>"} />,
    );

    expect(container.querySelector("blockquote")).toHaveTextContent(
      "Brokered quote",
    );
    expect(container).toHaveTextContent("Vec<String>");
    expect(container).toHaveTextContent("<NotATag>");
  });

  it("keeps dangerous tags, attributes, and URLs inert", () => {
    const { container } = render(
      <TextBlock
        text={[
          '<iframe src="https://example.com"></iframe>',
          '<img src=x onerror="alert(1)">',
          '&lt;img src=x onerror="alert(2)"&gt;',
          "[unsafe](javascript:alert(1))",
        ].join("\n")}
      />,
    );

    expect(container.querySelector("iframe")).not.toBeInTheDocument();
    expect(container.querySelector("img")).not.toBeInTheDocument();
    expect(container.querySelector("[onerror]")).not.toBeInTheDocument();
    expect(container).toHaveTextContent('&lt;img src=x onerror="alert(2)"&gt;');
    expect(
      screen.queryByRole("link", { name: "unsafe" }),
    ).not.toBeInTheDocument();
  });

  it("renders linked images without nesting anchors", () => {
    const { container } = render(
      <TextBlock
        text={
          "[![pixel](https://example.com/pixel.png)](https://nyxid.dev/security)"
        }
      />,
    );

    expect(container.querySelectorAll("a")).toHaveLength(1);
    expect(screen.getByRole("link", { name: "pixel" })).toHaveAttribute(
      "href",
      "https://nyxid.dev/security",
    );
    expect(screen.getByTitle("https://example.com/pixel.png").tagName).toBe(
      "SPAN",
    );
  });

  it("renders footnote markers and definitions without dropping content", () => {
    const { container } = render(
      <TextBlock text={"Scoped access[^1]\n\n[^1]: Brokered by NyxID."} />,
    );

    expect(container.querySelector("sup")).toBeInTheDocument();
    expect(container.querySelector("section")).toBeInTheDocument();
    expect(
      screen.getByText("Footnotes", { selector: "section > div" }),
    ).toBeInTheDocument();
    expect(screen.getByText(/Brokered by NyxID/)).toBeInTheDocument();
    const footnoteLinks = container.querySelectorAll('a[href^="#"]');
    expect(footnoteLinks.length).toBeGreaterThanOrEqual(2);
    for (const link of footnoteLinks) {
      expect(link).not.toHaveAttribute("target");
    }
  });

  it("glues the caret only to its adjacent paragraph", () => {
    const { container } = render(
      <TextBlock streaming text={"First paragraph.\n\nSecond paragraph."} />,
    );

    const paragraphs = container.querySelectorAll("p");
    const caret = container.querySelector("[data-streaming-caret]");
    expect(paragraphs).toHaveLength(2);
    expect(paragraphs[0]?.nextElementSibling).toBe(paragraphs[1]);
    expect(paragraphs[1]?.nextElementSibling).toBe(caret);
    expect(container.firstElementChild?.className).toContain(
      "[&>p:has(+_[data-streaming-caret])]:inline",
    );
    expect(container.firstElementChild?.className).not.toContain(
      "p:last-of-type",
    );
  });

  it("leaves a streaming caret standalone after a non-paragraph tail", () => {
    const { container } = render(
      <TextBlock
        streaming
        text={[
          "First paragraph.",
          "",
          "Second paragraph.",
          "",
          "| Service | State |",
          "| --- | --- |",
          "| Stripe | Ready |",
        ].join("\n")}
      />,
    );

    const caret = container.querySelector("[data-streaming-caret]");
    const paragraphs = container.querySelectorAll("p");
    expect(caret).toBeInTheDocument();
    expect(paragraphs).toHaveLength(2);
    expect(
      paragraphs[1]?.nextElementSibling?.querySelector("table"),
    ).toBeInTheDocument();
    expect(caret?.previousElementSibling?.tagName).toBe("DIV");
    expect(
      caret?.previousElementSibling?.querySelector("table"),
    ).toBeInTheDocument();
  });
});
