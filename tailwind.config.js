/** @type {import('tailwindcss').Config} */
export default {
  content: ["./index.html", "./src/**/*.{js,ts,jsx,tsx}"],
  darkMode: "class",
  theme: {
    extend: {
      colors: {
        surface: {
          950: "#0C0D10",
          900: "#121419",
          850: "#161920",
          800: "#1C2029",
          750: "#222733",
          700: "#2A303E",
          600: "#353C4D",
        },
        obsidian: {
          950: "#0C0D10",
          900: "#121419",
          850: "#161920",
          800: "#1C2029",
          750: "#222733",
          700: "#2A303E",
          600: "#353C4D",
        },
        gold: {
          200: "#EAD29D",
          300: "#DFB968",
          400: "#D4A853",
          500: "#C2953E",
          600: "#A67C2E",
          amber: "#D4A853",
        },
        accent: {
          DEFAULT: "#D4A853",
          hover: "#DFB968",
          muted: "#A67C2E",
        },
      },
      fontFamily: {
        sans: [
          "Inter",
          "Segoe UI Variable",
          "Microsoft YaHei UI",
          "PingFang SC",
          "system-ui",
          "-apple-system",
          "sans-serif",
        ],
        mono: [
          "JetBrains Mono",
          "Cascadia Mono",
          "Consolas",
          "ui-monospace",
          "monospace",
        ],
      },
      boxShadow: {
        panel: "0 12px 32px -12px rgba(0, 0, 0, 0.72)",
        popover: "0 16px 40px -10px rgba(0, 0, 0, 0.78)",
      },
      opacity: {
        12: "0.12",
        14: "0.14",
        16: "0.16",
        18: "0.18",
        22: "0.22",
        24: "0.24",
        28: "0.28",
        82: "0.82",
        88: "0.88",
        92: "0.92",
        98: "0.98",
      },
    },
  },
  plugins: [],
};
