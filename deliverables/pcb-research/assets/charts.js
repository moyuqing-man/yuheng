(function () {
  var style = getComputedStyle(document.documentElement);
  var accent = style.getPropertyValue('--accent').trim();
  var accent2 = style.getPropertyValue('--accent2').trim();
  var ink = style.getPropertyValue('--ink').trim();
  var muted = style.getPropertyValue('--muted').trim();
  var rule = style.getPropertyValue('--rule').trim();
  var bg2 = style.getPropertyValue('--bg2').trim();

  // --- Mermaid ---
  if (window.mermaid) {
    mermaid.initialize({
      startOnLoad: false,
      theme: 'neutral',
      securityLevel: 'loose',
      flowchart: { curve: 'basis', useMaxWidth: false, nodeSpacing: 24, rankSpacing: 34, padding: 8 },
      themeVariables: {
        fontFamily: '"Instrument Sans","Microsoft YaHei",sans-serif',
        fontSize: '12px',
        primaryColor: bg2,
        primaryBorderColor: rule,
        primaryTextColor: ink,
        lineColor: muted,
        tertiaryColor: bg2
      }
    });
    mermaid.run({ querySelector: 'pre.mermaid' });
  }

  // --- Chart: cost of late defect discovery ---
  var el = document.getElementById('chart-failure-cost');
  if (el && window.echarts) {
    var chart = echarts.init(el, null, { renderer: 'svg' });
    chart.setOption({
      animation: false,
      grid: { left: 70, right: 30, top: 24, bottom: 60 },
      tooltip: {
        trigger: 'axis',
        appendToBody: true,
        backgroundColor: bg2,
        borderColor: rule,
        textStyle: { color: ink },
        formatter: function (p) {
          return p[0].name + '<br/>相对修复成本：×' + p[0].value;
        }
      },
      xAxis: {
        type: 'category',
        data: ['原理图/布局阶段', 'DRC/DFM 阶段', '打样验证阶段', '量产/现场阶段'],
        axisLine: { lineStyle: { color: rule } },
        axisTick: { show: false },
        axisLabel: { color: muted, fontSize: 12, interval: 0 }
      },
      yAxis: {
        type: 'log',
        min: 1,
        max: 1000,
        axisLine: { show: false },
        axisTick: { show: false },
        splitLine: { lineStyle: { color: rule, type: 'dashed' } },
        axisLabel: { color: muted, fontSize: 12, formatter: '×{value}' }
      },
      series: [
        {
          type: 'bar',
          data: [1, 10, 100, 1000],
          barWidth: '42%',
          itemStyle: {
            color: function (p) {
              return p.dataIndex >= 2 ? accent2 : accent;
            },
            borderRadius: [3, 3, 0, 0]
          },
          label: {
            show: true,
            position: 'top',
            color: ink,
            fontSize: 12,
            fontWeight: 600,
            formatter: function (p) {
              return '×' + p.value;
            }
          }
        }
      ]
    });
    window.addEventListener('resize', function () {
      chart.resize();
    });
  }
})();